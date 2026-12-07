//! Real-time audio engine: cpal devices, DSP thread and mixing.
//!
//! Threading model:
//!
//! * The cpal **input callback** does nothing but copy samples into a queue. All
//!   the expensive work (resampling, RNNoise, Opus) happens on a worker thread,
//!   because overrunning an audio callback causes glitches on every platform.
//! * The **worker** pulls 10 ms blocks, runs the capture chain, packs two blocks
//!   into a 20 ms Opus frame and hands it to the session.
//! * Incoming packets are decoded per speaker by [`super::jitter::SpeakerBuffer`],
//!   mixed, and left in a queue that the cpal **output callback** drains.
//!
//! The worker is woken by whoever gave it something to do rather than waking up
//! to look. It used to poll every 2 ms, which on a phone is five hundred
//! wakeups a second whether or not anybody was talking — enough on its own to
//! keep the CPU out of its deep idle states for as long as the app was open.
//! See [`AudioShared::signal_work`].

use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::{Condvar, Mutex};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use super::adaptive::{AutoBitrate, BitrateMode, LinkReport};
use super::clipguard::ClipGuard;
use super::codec::{Quality, VoiceEncoder, FRAME_SAMPLES, SEQ_UNITS_PER_FRAME};
use super::deepfilter::Enhancer;
use super::dehiss::{DehissMode, Expander, SpectralSubtractor};
use super::denoise::{CaptureProcessor, NoiseProfile, FRAME_SIZE, SAMPLE_RATE};
use super::dsp::{interleaved_to_mono, Reverb};
use super::feedback::{FeedbackGuard, FeedbackMode};
use super::jitter::{
    SpeakerBuffer, DEFAULT_TARGET_FRAMES, MAX_TARGET_FRAMES, MIN_TARGET_FRAMES, SILENT_DB,
};
use super::paydown::Paydown;
use super::preview::PreviewChain;
use super::record::{DiagnosticRecorder, Recorded};
use super::relief::{self, ReliefLadder};
use super::resample::Resampler;
use super::spectrum::{SpectrumAnalyser, SpectrumFrame, TAP_PRE_GATE, TAP_RAW, TAP_SENT};
use super::timing::{Lap, Stage, StageTimings};
use super::waveform::{WaveformFrame, WaveformTap};

/// Where every stage of the capture chain stands, as of the last block.
///
/// Written on every block whether or not anybody is reading, unlike the
/// spectrum: it is a few dozen bytes behind an uncontended lock, and paying
/// that always is cheaper than the bug where the dots are stale because the
/// analyser happened to be disarmed. Only the transforms are worth gating.
///
/// Every field here is something the chain already worked out in order to
/// decide whether to open the microphone. None of it is computed for the
/// display's benefit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChainStatus {
    /// Still in the start-up hold; nothing below should be believed yet.
    pub warming_up: bool,
    /// RNNoise thought the last block was speech.
    pub vad_says_speech: bool,
    /// The last block cleared the SNR margin over the noise floor.
    pub snr_says_speech: bool,
    /// The noise gate is passing audio.
    pub gate_open: bool,
    /// Whether voice activation *would* open, whatever mode is actually set.
    ///
    /// Reported in every mode on purpose. A rider on push-to-talk who cannot
    /// be heard wants to know whether voice activation would have opened, and
    /// a rider on voice activation who is being cut off wants to see the moment
    /// it decides against them. This is the instantaneous decision, without the
    /// hold and fade envelope, which only runs in voice-activated mode.
    pub would_pass_voice_activated: bool,
    /// Audio actually went to the encoder on the last block.
    pub transmitting: bool,
    /// The microphone is muted, which overrules everything above.
    pub muted: bool,
    /// Echo removed on the last block, in dB.
    pub erle_db: f32,
    /// Whether echo cancellation is switched on at all.
    pub aec_enabled: bool,
    /// Whether the ladder has it on the short filter — half the taps, half the
    /// echo path covered, a fifth of the cost.
    pub aec_shortened: bool,
    /// Where the canceller has decided the echo is, how convinced it is
    /// (0..1), how far apart the arrivals are, and how much of that the filter
    /// covers. Milliseconds except the confidence.
    ///
    /// **`erle_db` alone cannot distinguish a canceller that is failing from
    /// one with no echo to cancel** — both report nothing removed. The
    /// alignment is what separates them: a confident lag with no ERLE is a
    /// filter that found the echo and cannot remove it, and no confidence at
    /// all is a filter that never found it.
    pub aec_lag_ms: f32,
    pub aec_confidence: f32,
    pub aec_spread_ms: f32,
    pub aec_window_ms: f32,
    /// Which of the two cancellers is running.
    ///
    /// **The four numbers above do not mean the same thing for both**, and
    /// without this the panel would present them as if they did. AEC3 reports a
    /// confidence that is only ever 0 or 1 — it has found the echo or it has
    /// not — and no spread at all, because it is partitioned across the whole
    /// range instead of aimed at one arrival. The old filter reports a real
    /// fraction and a real spread, and a rider reading `0.0 ms` of spread off a
    /// canceller that never measures it would be reading a fact that was never
    /// established.
    pub aec3: bool,
    /// How periodic the block was, and the bar it had to clear.
    ///
    /// **The last of the three quantities the transmit decision is made on to
    /// reach the panel.** The level and the floor were already here and the
    /// margin arrives as [`Self::activation_threshold_db`]; periodicity went to
    /// the recorder and nowhere else, so what the pitch search decided could
    /// only be read after the ride, from a file.
    ///
    /// The threshold rides beside it because it moves with the profile — a
    /// helmet asks for *less* periodicity, not more, since a helmet muffles the
    /// voice it is judging — so a bare score cannot be read without it.
    pub harmonicity: f32,
    pub voiced_threshold: f32,
    /// Gain the AGC is applying, in dB.
    pub agc_gain_db: f32,
    /// Whether the noise floor is being held down, and for how long in ms.
    ///
    /// The floor may not climb while something is speaking, so that a held
    /// phrase cannot drag its own background estimate up onto itself. A held
    /// floor and a genuinely low one are indistinguishable in the number
    /// alone, which is why the state is published beside it.
    pub floor_held: bool,
    pub floor_held_ms: u32,
    /// Times the freeze has been overruled by its watchdog this session.
    ///
    /// **Expected to be zero.** The freeze can be triggered by the gate being
    /// open, and the gate opens relative to the floor being frozen, so the two
    /// can latch; the watchdog breaks that after a minute. A count above zero
    /// says it had to.
    pub floor_watchdog_trips: u32,
    /// How much quieter the microphone is than what the speaker played, in dB,
    /// and how many blocks that rests on. `None` until the far end has made a
    /// sound loud enough to measure against.
    ///
    /// **Nothing else in the chain measures the path the canceller is
    /// cancelling.** `erle_db` says how well our canceller is doing and says
    /// nothing about whether there was anything to do — and those look
    /// identical from inside. See `super::coupling` for what the numbers mean
    /// and which way the measurement errs.
    pub erl_db: Option<f32>,
    pub erl_blocks: u32,
    /// The onset SNR the Auto profile was last chosen from, in dB, and `None`
    /// before the first phrase.
    ///
    /// **The input to the choice, published beside its output.** The panel
    /// already shows which profile is in force; without the number behind it, a
    /// rider whose Auto lands on `Helmet` in a quiet room can see that it did
    /// and nothing about why. The two together say whether the chooser measured
    /// the room wrongly or read a correct measurement wrongly, which are
    /// different bugs.
    pub auto_snr_db: Option<f32>,
    /// The two SNRs the profile bands are divided at, in dB.
    ///
    /// **Carried rather than known by the panel.** They are two numbers with
    /// one owner, and a painter that drew its own copies would keep drawing the
    /// old ones after the owner moved — silently, since a line in the right
    /// place and a line in the wrong place are the same line.
    /// The restoring bell: how much it is lifting, where, and what the two
    /// steps behind it cost per block.
    ///
    /// **Nested inside `Suppression` rather than a stage of its own**, so these
    /// are reported here instead of through the ladder's timings, whose eight
    /// stages tile a block exactly and would double-count them.
    pub restore_gain_db: f32,
    pub restore_centre_hz: f32,
    pub restore_peak_ms: f32,
    pub restore_filter_ms: f32,
    /// The bell's width and its ceiling — constants, sent so the panel can draw
    /// the curve without holding its own copies of them.
    pub restore_q: f32,
    pub restore_max_db: f32,
    pub auto_snr_helmet_below_db: f32,
    pub auto_snr_standard_below_db: f32,
    /// What the clip guard is holding back off the rider's input gain, in dB.
    ///
    /// Never positive, and zero whenever the guard is idle. **The gain slider
    /// does not move with it** — the rider's setting is theirs and is what gets
    /// saved, so this is the only place the difference between the two is
    /// visible. A rider who has set the slider to +18 on a microphone that
    /// cannot take it sees `-6` here and the reason their voice is quieter than
    /// the slider suggests.
    pub input_trim_db: f32,
    /// Post-suppression level, the noise floor under it, and the level a block
    /// has to reach to count as speech. All dBFS.
    pub level_db: f32,
    pub noise_floor_db: f32,
    pub activation_threshold_db: f32,
    /// Which suppression profile is in force, as its index.
    pub profile: u8,
    /// Which transmit mode is set, as its index.
    pub transmit_mode: u8,
    /// De-hiss and feedback-guard modes, as their indices.
    pub dehiss_mode: u8,
    pub feedback_mode: u8,
    /// The speech enhancer at the head of the chain: whether it is running,
    /// and the worst frame it has seen in microseconds.
    ///
    /// Two states worth telling apart and one number. It can be off because
    /// the model never loaded, or off because it could not keep up and
    /// switched itself off — the first is a broken build, the second is a
    /// phone, and a rider reporting either wants to be told which.
    pub enhancer_on: bool,
    pub enhancer_gave_up: bool,
    pub enhancer_worst_us: u32,
    /// How far down the whole-chain performance ladder this device has gone —
    /// [`super::relief::Relief::index`]. 0 means nothing has been given up.
    ///
    /// **Published so the panel can strike through what is no longer running.**
    /// A stage that has been given up looks identical to one that is working
    /// from every other number here, and a rider who cannot see it has no way
    /// to tell a quiet chain from a crippled one.
    pub relief: u8,
    /// Which rung the enhancer is on — [`super::deepfilter::Effort::index`].
    ///
    /// **Published because a rider comparing two phones cannot otherwise tell
    /// why one sounds different.** The enhancer steps itself down on a device
    /// that misses the block deadline, and a device running reduced sounds
    /// unlike one running full while every other number on the panel matches.
    pub enhancer_effort: u8,
    /// Whether the cheap model is the one loaded, rather than the low-latency
    /// one the app ships by default.
    ///
    /// **Published because turning the setting on changed nothing a rider
    /// could see.** The panel already named the effort rung — `Full`,
    /// `Reduced`, `Light`, `Off` — and those are stages *within* a model, so a
    /// phone running the cheap model at full effort read exactly like one
    /// running the expensive model at full effort. The one control a rider has
    /// over which model runs had no readout at all, and `Light` on the effort
    /// row is a different thing from the "Light noise model" setting, which
    /// made the pair actively misleading rather than merely silent.
    ///
    /// Three ways to arrive here and the panel does not distinguish them,
    /// because the question it answers is "what is running": the setting, the
    /// ladder's `SimpleModel` rung, and a single-core device that takes it up
    /// front — see [`super::deepfilter::simple_model_wanted`].
    pub enhancer_simple_model: bool,
}

impl Default for ChainStatus {
    fn default() -> Self {
        Self {
            warming_up: true,
            vad_says_speech: false,
            snr_says_speech: false,
            gate_open: false,
            would_pass_voice_activated: false,
            transmitting: false,
            muted: false,
            erle_db: 0.0,
            aec_enabled: true,
            aec_shortened: false,
            aec_lag_ms: 0.0,
            aec_confidence: 0.0,
            aec_spread_ms: 0.0,
            aec_window_ms: 0.0,
            aec3: false,
            harmonicity: 0.0,
            voiced_threshold: 0.0,
            agc_gain_db: 0.0,
            floor_held: false,
            floor_held_ms: 0,
            floor_watchdog_trips: 0,
            erl_db: None,
            erl_blocks: 0,
            restore_gain_db: 0.0,
            restore_centre_hz: 0.0,
            restore_peak_ms: 0.0,
            restore_filter_ms: 0.0,
            restore_q: super::denoise::RESTORE_Q,
            restore_max_db: super::denoise::RESTORE_MAX_DB,
            auto_snr_db: None,
            auto_snr_helmet_below_db: super::denoise::SNR_HELMET_BELOW_DB,
            auto_snr_standard_below_db: super::denoise::SNR_STANDARD_BELOW_DB,
            input_trim_db: 0.0,
            level_db: -120.0,
            noise_floor_db: -100.0,
            activation_threshold_db: -100.0,
            profile: 0,
            enhancer_on: false,
            enhancer_gave_up: false,
            enhancer_worst_us: 0,
            enhancer_effort: 0,
            enhancer_simple_model: false,
            relief: 0,
            transmit_mode: 0,
            dehiss_mode: 0,
            feedback_mode: 0,
        }
    }
}

/// Whether a diagnostic recording is running, and how it is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingState {
    pub active: bool,
    /// Blocks storage could not keep up with. Reported rather than hidden: a
    /// recording with gaps in it is still useful, and a recording with gaps
    /// nobody knows about is a measurement waiting to be wrong.
    pub dropped_blocks: u64,
    /// Where the files are being written, for the interface to offer to share.
    pub directory: String,
}

use crate::error::{CoreError, Result};
use crate::net::audio_packet::VoicePacket;

/// When to actually send audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransmitMode {
    /// Open the mic automatically when speech is detected.
    VoiceActivity,
    /// Only while the user holds the key — the safest option on a bike, since
    /// it cannot be tripped by a gust or a passing lorry.
    PushToTalk,
    /// Always on.
    Continuous,
}

/// Caps the queues so a stalled consumer cannot grow memory without bound.
const MAX_QUEUED_INPUT_SAMPLES: usize = SAMPLE_RATE as usize; // 1 second
const MAX_QUEUED_OUTPUT_SAMPLES: usize = SAMPLE_RATE as usize / 2;

/// How long the room tail takes to fall 60 dB.
///
/// Short on purpose. Enough that a gated voice stops sounding like a switch
/// being thrown, not so much that speech smears into itself — intelligibility
/// matters more here than atmosphere.
const REVERB_DECAY_SECS: f32 = 0.28;

/// How much of the tail is mixed under the voice.
const REVERB_WET: f32 = 0.16;

/// The shortest gap between two rebuilds forced by a stream reporting itself
/// dead. See where it is used for why there is a floor at all.
const REOPEN_INTERVAL: Duration = Duration::from_secs(1);

/// Try long enough for an iOS hands-free route to settle, not for the lifetime
/// of a call whose device really is gone.
const REOPEN_RETRIES: u8 = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReopenTarget {
    Pair,
    TapInput,
}

#[derive(Clone, Copy)]
struct FailedReopen {
    generation: u64,
    target: ReopenTarget,
    remaining: u8,
    due: Instant,
}

impl FailedReopen {
    fn schedule(
        previous: Option<Self>,
        generation: u64,
        target: ReopenTarget,
        now: Instant,
    ) -> Option<Self> {
        let remaining = previous
            .filter(|retry| retry.target == target && retry.generation == generation)
            .map_or(REOPEN_RETRIES, |retry| retry.remaining - 1);
        (remaining != 0).then_some(Self {
            generation,
            target,
            remaining,
            due: now + REOPEN_INTERVAL,
        })
    }

    fn delay(
        self,
        generation: u64,
        audio_wanted: bool,
        tap_input_wanted: bool,
        now: Instant,
    ) -> Option<Duration> {
        // A close, or a newer device/capture request, beats the retry. In
        // particular a disconnected call must never take its microphone back.
        (audio_wanted
            && generation == self.generation
            && (self.target == ReopenTarget::Pair || tap_input_wanted))
            .then(|| self.due.saturating_duration_since(now))
    }
}

/// How long the capture stream may go without delivering a buffer before it is
/// treated as dead.
///
/// Also the device thread's idle wake interval, since that is what paces the
/// check. One second is many times the longest ordinary gap between callbacks
/// and short enough that the hole in a conversation is a stumble rather than a
/// dropped call.
const CAPTURE_WATCHDOG: Duration = Duration::from_secs(1);

/// How long the device thread sleeps when the devices are shut.
///
/// Every wake with nothing open is pure cost. The thread is woken by the
/// condvar whenever anything actually changes, so this is only a backstop
/// against a missed signal rather than how work is noticed.
const IDLE_WAKE: Duration = Duration::from_secs(30);

/// How much audio the far end hears past the detector's last speech block.
///
/// # What it is for
///
/// A threshold lands mid-word. The unvoiced consonant that ends a sentence —
/// the "t" in "right", an "s", an "f" — carries a fraction of the energy of
/// the vowel before it and falls below the gate while the word is still being
/// said, so the far end hears the word truncated and waits for the rest.
///
/// # Why it is a second and not the 200 ms that carries a consonant
///
/// **Because the detector flaps on quiet speech, and a tail long enough to
/// carry a consonant is nowhere near long enough to cover that.** A rider
/// talking softly drops below the bar between syllables, so a phrase arrives
/// as several fragments and the *Voice detected* dot alternates. Carrying the
/// trailing "t" is the smaller of the two jobs.
///
/// Measured with `tools/vad/hangover.py` over the 10 voice-activated rides in
/// the corpus — 323 gaps between detected speech runs, 401 s of airtime:
///
/// | Tail | Airtime | Transmit runs | Phrases held together |
/// |---|---|---|---|
/// | 200 ms — what shipped | 401 s | 151 | — |
/// | 500 ms | +10.0% | 121 | 30 |
/// | **1000 ms** | **+22.7%** | **92** | **59** |
/// | 1500 ms | +32.4% | 71 | 80 |
///
/// A second bridges gaps up to 1240 ms once the look-ahead is added, which
/// reaches p75 of the gap distribution (1260 ms). It closes 59 of the 323
/// places a phrase currently comes apart, and the median transmission goes
/// from 1.74 s to 3.61 s — which is the flapping, in the one column that shows
/// it.
///
/// **It is not free and the cost is not the bandwidth.** 22.7% more airtime
/// matters less than what that airtime contains: after a rider stops talking
/// the channel now stays open for a full second, so the far end hears a second
/// of helmet, wind, or whatever is playing. On the voice-over-music ride that
/// is a second of music per phrase, and `docs/MUSIC_GATE.md` is the record of
/// how hard that has been to keep out by other means. If music leakage gets
/// worse after this, **this is the first thing to look at**, and 500 ms is the
/// obvious half-step.
const VAD_TAIL_MS: usize = 1000;

/// The tail in samples, which is what the hold is built from at each opening.
///
/// **This used to be a whole-hold constant** — the tail plus the look-ahead,
/// less the fade — and it stopped being one when [`super::paydown`] made the
/// delay vary from 240 ms to 200 within a phrase. The hold is now computed per
/// opening from what the delay line is actually holding; see the call site.
const VAD_TAIL_SAMPLES: usize = SAMPLE_RATE as usize * VAD_TAIL_MS / 1000;

/// And how long it then takes to reach silence.
///
/// A ramp rather than a second cliff: cutting a signal to zero in one sample
/// is a click, and a click at the end of every sentence is more noticeable
/// than the truncation this is fixing. Short, because its job is only to avoid
/// that click — a long ramp is not a gentler ending, it is speech sent at the
/// wrong level.
const VAD_FADE_MS: usize = 30;
const VAD_FADE_SAMPLES: usize = SAMPLE_RATE as usize * VAD_FADE_MS / 1000;

/// How far the transmit decision runs ahead of the audio it is applied to.
///
/// [`VAD_HOLD_SAMPLES`] and [`VAD_FADE_SAMPLES`] protect the *end* of a
/// phrase. Nothing protected the beginning, and the beginning is the harder
/// problem: a detector cannot decide a block is speech until it has the block,
/// so by the time the gate opens the sound that opened it has already been
/// discarded. What goes missing is precisely the quiet leading edge — a word
/// starting on "s", "f" or "h" arrives with its first consonant sheared off,
/// and "sixty" becomes "ixty".
///
/// No threshold fixes this, because the fault is not the threshold. It is that
/// the decision is causal and the sound is not. So the audio is delayed and
/// the decision is not.
///
/// # 80 ms was reasoned; 160 is measured
///
/// The original figure came from "a leading fricative runs 50–100 ms". A rider
/// then reported word starts on "p", "sh" and "ch" being swallowed, and
/// `tools/vad/onset_lead.py` measured what the openings on three real rides
/// actually needed — walking back from each opening through the microphone
/// signal to where it left its own local background:
///
/// | Look-ahead | Openings fully covered | Still clipped, of 69 |
/// |---|---|---|
/// | 80 ms | 89.9% | 7 |
/// | 120 ms | 91.3% | 6 |
/// | **160 ms** | **94.2%** | **4** |
/// | 240 ms | 95.7% | 3 |
/// | 320 ms | 98.6% | 1 |
///
/// So roughly one word start in ten was losing its first sound, and 160 ms is
/// the knee — it nearly halves that for the smallest step. It is *not* a cure:
/// four openings in sixty-nine are still clipped and the tail of the
/// distribution runs to 390 ms.
///
/// **Going further is the wrong shape.** This is one-way latency paid on every
/// transmission, for ever, to protect the first tenth of a second of an
/// utterance — 320 ms here would put mouth-to-ear near half a second, which is
/// a worse conversation than a clipped consonant. The fix for the tail is to
/// pay the delay down after the phrase opens rather than carry it always; see
/// `docs/ONSET_LATENCY.md`.
///
/// Paid **only in voice-activated mode** — push-to-talk and continuous have no
/// threshold to be late for and are not delayed at all.
/// How long the input may be bit-exact zero before the streams are rebuilt.
///
/// **Half a second, which is long enough not to chase a transition and short
/// enough that a rider does not give up.** The platform reconfigures its
/// session on every capture change, and for a moment either side of that there
/// is legitimately nothing arriving; reopening into the middle of it would
/// fight the very thing being waited for.
const DEAD_INPUT_SAMPLES: u64 = (SAMPLE_RATE as u64) / 2;

/// How long the microphone may return bit-exact zero before it is reported.
///
/// Two seconds. Long enough that a device switch or a route change passing
/// through silence does not cry wolf, short enough that a rider who looks at
/// the panel after a failed call finds it already said so.
const SILENT_BLOCKS_BEFORE_WARNING: u32 = 200;

const ONSET_LOOKAHEAD_MS: usize = 160;
const ONSET_LOOKAHEAD_SAMPLES: usize = SAMPLE_RATE as usize * ONSET_LOOKAHEAD_MS / 1000;

/// Frames of incoming audio a loss measurement is taken over.
///
/// 100 frames is two seconds. Short enough to react while a rider is still in
/// the dead spot, long enough that the answer is a rate rather than a coin
/// flip — a single frame either arrived or it did not, and averaging those one
/// at a time measures nothing.
const LOSS_WINDOW_FRAMES: u64 = 100;

/// Protection is set in steps of this many percent.
const PROTECTION_STEP: u8 = 5;

/// Protection, floor and ceiling — both 100, so it is simply always on.
///
/// **This used to be a ladder from 5 to 40 driven by measured loss, and the
/// ladder was measured to do nothing.** `core/tests/fec_cost.rs` encodes 30
/// seconds of a real ride at every setting and counts the bytes:
///
/// ```text
///     0%   23888 bit/s
///    10%   21080 bit/s
///    20%   20849 bit/s
///   100%   20869 bit/s
/// ```
///
/// Two things fall out of that. Turning protection on *lowers* the rate rather
/// than raising it — Opus drops the primary to make room, and on audio this
/// noisy it emits the redundant copy rarely enough that the net is smaller.
/// And from 10% upward the size does not move at all, so every rung the ladder
/// could choose cost the same. The reasoning the ladder rested on — that
/// protection is "a real trade" bought out of the audio's bitrate — is not
/// what the encoder actually does here.
///
/// So there is nothing to ration and no reason to ration it. Asking for 100
/// tells Opus to protect every frame it can, and the measured cost of that
/// against 20% is zero bytes.
///
/// **What this does not do is guarantee recovery.** The redundant copy still
/// travels in the *next* packet, so it survives a single lost packet and not a
/// burst; `core/tests/fec_audition.rs` renders what that sounds like. Raising
/// the number cannot fix a gap where the packet carrying the copy was lost
/// too. Kept as two constants rather than one so that a future measurement
/// showing a real cost has somewhere to put a ceiling back.
const MIN_PROTECTION_PCT: u8 = 100;
const MAX_PROTECTION_PCT: u8 = 100;

/// Holds the audio back so the transmit decision can be made with hindsight.
///
/// See [`ONSET_LOOKAHEAD_SAMPLES`]. Split out from the worker so the claim it
/// makes is testable: the worker itself needs a sound card, and "the first
/// consonant survives" is not something to find out on a motorway.
#[derive(Default)]
pub struct OnsetDelay {
    ring: VecDeque<f32>,
}

impl OnsetDelay {
    pub fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(ONSET_LOOKAHEAD_SAMPLES + 2048),
        }
    }

    /// Replaces `block` with audio [`ONSET_LOOKAHEAD_SAMPLES`] older.
    ///
    /// Returns false while there is not yet anything old enough, in which case
    /// `block` is left alone and the caller must send nothing — passing the
    /// current block through instead would defeat the delay on exactly the
    /// first word after the mode was chosen, which is the one a rider notices.
    pub fn shift(&mut self, block: &mut [f32]) -> bool {
        self.ring.extend(block.iter().copied());
        if self.ring.len() < ONSET_LOOKAHEAD_SAMPLES + block.len() {
            return false;
        }
        for s in block.iter_mut() {
            *s = self.ring.pop_front().unwrap_or(0.0);
        }
        true
    }

    pub fn clear(&mut self) {
        self.ring.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

/// Runs one block through the voice-activation look-ahead and reports whether
/// it is still priming, in which case nothing may be sent.
///
/// **Nothing captured under mute enters the line.** The look-ahead holds up to
/// 240 ms; anything pushed into it while muted would be what the open gate
/// emits first after unmute — speech the rider muted to keep private. So mute
/// drops whatever the line held and feeds it nothing, and after unmute it
/// re-primes from fresh audio: the first words are delayed, never replaced.
fn delay_for_transmit(delay: &mut Paydown, block: &mut [f32], muted: bool) -> bool {
    if muted {
        if !delay.is_empty() {
            delay.clear();
        }
        return false;
    }
    !delay.shift(block)
}

/// Shared state between the callbacks, the worker and the API layer.
pub struct AudioShared {
    /// Raw mono 48 kHz samples captured from the microphone.
    capture_queue: Mutex<VecDeque<f32>>,
    /// Mixed mono 48 kHz samples awaiting playback.
    playback_queue: Mutex<VecDeque<f32>>,
    /// Loopback monitoring, kept apart from [`Self::playback_queue`].
    ///
    /// It has to bypass the echo reference. The canceller's whole premise is
    /// that the reference is a far-end signal, uncorrelated with whoever is
    /// talking into the microphone. Monitoring makes the reference a copy of
    /// the near-end talker, so the filter converges on subtracting the user's
    /// own voice — which is heard as the wanted signal vanishing and only the
    /// residual howl remaining.
    monitor_queue: Mutex<VecDeque<f32>>,
    /// Per-speaker decode buffers.
    ///
    /// Keyed by a *stream key*, not a bare session id: two servers hand out
    /// session ids independently, so with dual connections the same id can refer
    /// to different people. See [`stream_key`].
    speakers: Mutex<HashMap<u64, SpeakerBuffer>>,
    transmitting: AtomicBool,
    muted: AtomicBool,
    deafened: AtomicBool,
    /// Input level in dBFS * 100, for the UI meter.
    input_level: AtomicU32,
    /// Output level in dBFS * 100, so the UI can show playback activity.
    output_level: AtomicU32,
    /// Level voice activation currently opens at, in dBFS * 100. Tracks the
    /// background noise, so it is worth showing rather than a fixed number.
    activation_threshold: AtomicU32,
    noise_floor: AtomicU32,
    /// Whether the last processed block counted as speech.
    speech_detected: AtomicBool,
    running: AtomicBool,

    /// Set when the worker has something to do, cleared when it takes it up.
    ///
    /// A flag rather than a bare condvar because the signal can arrive while
    /// the worker is still busy with the previous block. A notification sent
    /// then is simply lost, and the work it was announcing would wait for the
    /// timeout instead of being picked up on the next pass.
    work_pending: Mutex<bool>,
    work_ready: Condvar,

    /// Woken when [`Self::set_devices`] changes the requested devices.
    ///
    /// Guards nothing itself; [`Self::device_generation`] is still the value
    /// being watched. The mutex exists so the watcher can re-read that
    /// generation and go to sleep atomically, which is what stops a change
    /// landing in the gap between the two and being slept through.
    device_wake: Mutex<()>,
    device_changed: Condvar,

    /// Whether the capture and playback devices should be open at all.
    ///
    /// False until somebody asks. The engine used to open both the moment it
    /// started and hold them for the life of the process, which meant the
    /// microphone was live — and said so, in the status bar — from the first
    /// launch until the app was killed, whether or not there was anyone to
    /// talk to. It also pinned a Bluetooth headset to the hands-free profile,
    /// so music played through a helmet intercom dropped to telephone
    /// bandwidth for as long as this app was merely open.
    audio_wanted: AtomicBool,
    /// Listens for the tap gesture in whichever microphone is open.
    ///
    /// **Fed from the input callback, so it hears the raw device** — the
    /// helmet while capturing, the phone's own while listening — before any
    /// of the chain and whether or not the chain runs at all.
    /// The same, for the phone's own microphone, by amplitude alone.
    ///
    /// **Two detectors, not one, at a rider's request.** The two microphones
    /// are not the same problem: the phone's is a full-band contact impact
    /// with nothing else touching the case, while a helmet has to survive
    /// plosives from two centimetres away, this app's own cues arriving a
    /// round trip late, and a narrowband link. One shared rule was
    /// simultaneously too strict for the phone and too loose for the helmet.
    ///
    /// Only one of the two is ever fed, chosen by the route, so the paths can
    /// be tuned independently — which is the whole point of having them.
    tap_phone: Mutex<crate::audio::tap_phone::PhoneTapDetector>,
    /// Whether a completed gesture should act. The counters move either way,
    /// so the panel can show the signal while somebody works out why nothing
    /// fires.
    tap_enabled: AtomicBool,
    /// Completed gestures, counting up. Polled rather than pushed: the
    /// detection happens on the audio thread, which is no place to reach for
    /// an event sink.
    tap_gestures: AtomicU64,

    /// Whether to open the input half. See [`AudioShared::capture_wanted`].
    capture_wanted: AtomicBool,

    /// A stream has told us it is dead and wants the pair rebuilt.
    ///
    /// Set from cpal's error callback, cleared by the device thread when it
    /// acts. A flag as well as a generation bump so that a device reporting the
    /// same failure repeatedly asks once.
    reopen_pending: AtomicBool,
    /// iOS has yielded the audio session to another system activity. Keep
    /// the call's intent, but do not attempt to open hardware until it ends.
    platform_interrupted: AtomicBool,
    /// Odd while an interruption has made playout unavailable. The value also
    /// invalidates a frame the mixer decoded concurrently with that boundary.
    interruption_playout_epoch: AtomicU64,

    /// Bumped by every capture callback, watched by the device thread.
    ///
    /// The only honest evidence that the microphone is still being read. A
    /// stream that has been taken away stops calling back, and on Android it
    /// does not reliably say so first — so silence here is the signal, and
    /// there is no other.
    capture_ticks: AtomicU64,

    /// Speakers whose audio is actually playing, as against still buffering.
    ///
    /// Kept apart from [`Self::active_speakers`], which counts anyone we owe
    /// audio to and is what decides whether the mixer needs waking. This one
    /// answers a narrower question — is there a stream mid-flow that ought to
    /// be producing sound right now — which is the only one a dropout counter
    /// may be gated on.
    playing_speakers: AtomicU32,

    /// The backlog every speaker buffer returns to, in 20 ms frames.
    ///
    /// Lives here rather than in each buffer because buffers come and go with
    /// the people talking, and a setting that only reached whoever happened to
    /// be speaking when it was changed would be no setting at all.
    jitter_target_frames: AtomicUsize,

    /// How the most recent open attempt went, for whoever asked for it.
    ///
    /// Opening a device is the one part of this that routinely fails for
    /// reasons the user can do something about — no microphone, permission
    /// refused, a headset claimed by another app — so the answer has to get
    /// back to the caller rather than into a log.
    open_outcome: Mutex<Option<std::result::Result<(), String>>>,
    open_settled: Condvar,

    /// Microphone gain in dB * 100, applied before the DSP chain so the meter
    /// reflects what the pipeline actually sees.
    input_gain_db: AtomicI32,
    /// Playback attenuation in dB * 100.
    output_volume_db: AtomicI32,
    /// Loopback: route the processed microphone straight to playback so the
    /// user can hear exactly what the far end would hear.
    monitor: AtomicBool,
    /// Samples the output callback had to invent because the playback queue
    /// was dry, and samples the input callback threw away because the worker
    /// was behind.
    ///
    /// Choppy audio has several possible causes that sound identical, and
    /// these two counters separate them: an output underrun means nothing was
    /// ready to play, a capture drop means the microphone outran the DSP, and
    /// neither moving means the gaps are arriving already in the stream.
    underrun_samples: AtomicU64,
    capture_dropped_samples: AtomicU64,
    /// How many speakers the mixer last found streaming.
    ///
    /// The underrun counter is gated on this. An empty playback queue is the
    /// normal, correct state when nobody is talking — counting that as a
    /// dropout buries the real ones under hours of ordinary silence.
    active_speakers: AtomicU32,
    /// Frames of incoming audio invented by concealment, and decoded from real
    /// packets. Reported so a hiss can be attributed rather than argued about.
    concealed_frames: AtomicU64,
    decoded_frames: AtomicU64,
    /// Loss the receive side is currently seeing, in percent, smoothed.
    ///
    /// Fed to the *encoder*, which is a substitution that has to be stated
    /// rather than buried: this measures what is arriving here and spends bits
    /// protecting what is leaving. They are different directions of a
    /// different path, and nothing on the wire reports the one that matters —
    /// Mumble carries no receiver report, so a sender is never told what the
    /// far end failed to get.
    ///
    /// It is a good proxy for the reason it exists. The links that motivate
    /// adaptive protection are a rider in a dead spot, a cell handover, a
    /// congested tower — conditions of the *path*, which both directions
    /// share. It is a poor proxy for one-sided congestion, and there is no
    /// signal available that would be better.
    inbound_loss_pct: AtomicU32,
    /// Counter values at the last loss measurement, so a rate can be taken
    /// from totals that only ever climb.
    loss_mark: Mutex<(u64, u64)>,
    /// Tightest bandwidth allowance among the servers this rider is on, in bits
    /// per second; 0 when none of them said. Written by the session layer, read
    /// by the capture worker. See [`super::bandwidth`].
    bandwidth_cap_bps: AtomicU32,
    /// What this engine would send if no server capped it: the bitrate of
    /// [`AudioConfig::quality`]. Seeded by [`AudioEngine::start`].
    ///
    /// It used to be [`super::bandwidth::preferred_bps`], a constant for
    /// `Balanced`, which the worker's first budget poll then wrote over the
    /// encoder — so `High` and `Low` lasted exactly one block and every rider
    /// sent 24 kbit/s whatever they had chosen.
    preferred_bitrate_bps: AtomicU32,
    /// Whether [`Self::preferred_bitrate_bps`] is the rider's fixed number or
    /// follows the link, and the state of the latter. See [`super::adaptive`].
    bitrate_mode: Mutex<(BitrateMode, AutoBitrate)>,
    /// What the encoder is actually set to, published for the interface: a
    /// rider whose quality has been reduced by a server should be able to see
    /// that rather than wonder.
    encoder_bitrate_bps: AtomicU32,
    /// Whether incoming speakers are levelled towards a common loudness.
    normalise_levels: AtomicBool,
    /// Whether a short room tail is added to incoming voices.
    reverb_enabled: AtomicBool,
    /// The room itself. Applied to the mixed speakers only, so it never
    /// touches a notification cue or the loopback monitor — a cue is a signal,
    /// not something anyone is meant to hear across a room.
    reverb: Mutex<Reverb>,
    /// Whether the echo canceller is active.
    ///
    /// Worth exposing rather than always-on: on a headset there is no acoustic
    /// path to cancel, so the filter can only subtract things it should not,
    /// and being able to take it out of the chain is the quickest way to find
    /// out whether it is the thing damaging the audio.
    echo_cancellation: AtomicBool,
    /// Which feedback guard is in use, as a [`FeedbackMode`] discriminant.
    feedback_mode: AtomicU8,
    /// 0 off, 1 expander, 2 spectral subtraction. Live-settable like the rest.
    dehiss_mode: AtomicU8,
    /// How the microphone opens, and how hard the suppressor works.
    ///
    /// Held here rather than read from the startup config, which is where they
    /// used to live: the capture loop copied the config once and nothing could
    /// reach it afterwards, so changing either in settings did nothing at all
    /// until the app was restarted.
    transmit_mode: AtomicU8,
    noise_profile: AtomicU8,

    /// Capture blocks the worker has processed, ever.
    ///
    /// Counted rather than timed, for the same reason the capture watchdog
    /// counts: a clock can jump — a phone sleeping, a time zone changing, NTP
    /// stepping — and a block count cannot.
    blocks_processed: AtomicU64,
    /// The block index up to which somebody wants a spectrum.
    ///
    /// The diagnostics analyser is the most expensive thing in the capture
    /// chain and it is worth nothing when nobody is looking, so it is armed by
    /// being *asked* rather than by being switched on.
    ///
    /// There is deliberately no matching "off". Every explicit off has a path
    /// that misses it — the diagnostics panel is never disposed, only slid off
    /// screen; the app can be backgrounded; the engine can be restarted
    /// underneath the interface — and a missed off leaves three transforms per
    /// block running in a rider's pocket for the rest of the session. Asking
    /// extends the arming by half a second; stop asking, and it lapses.
    spectrum_until: AtomicU64,
    /// The most recent analysis, if any has been produced.
    spectrum: Mutex<Option<SpectrumFrame>>,
    /// Armed the same way and for the same reasons as [`Self::spectrum_until`],
    /// for the raw window the background classifier eats.
    ///
    /// Separate from the spectrum's arming rather than sharing it: the two are
    /// wanted at different times. The panel wants bands while a rider is
    /// looking at it; the classifier wants samples while `Auto` is chosen,
    /// which is usually with the panel shut and the phone in a pocket. Sharing
    /// one flag would mean either the analyser ran for the classifier's sake or
    /// the classifier stopped when the panel closed.
    waveform_until: AtomicU64,
    /// The most recent window of raw microphone audio at 16 kHz.
    ///
    /// Boxed because it is 62 kB and this is swapped, not copied through, on
    /// the audio thread.
    waveform: Mutex<Option<Box<WaveformFrame>>>,
    /// The loudest sample seen on the microphone since the last read, and how
    /// many samples have hit full scale.
    ///
    /// Deliberately about the *input*, which nothing else here measures: every
    /// other level in this struct is taken after the chain has worked on the
    /// block. Stored as bits so the peak can be published from the audio
    /// thread without a lock.
    input_peak_bits: AtomicU32,
    input_clipped: AtomicU64,
    /// Capture blocks delivered, and how many of those were bit-exact zero.
    ///
    /// **A run-length watchdog cannot see this fault.** The warning below
    /// fires after two seconds of *consecutive* silence, which is right for
    /// the Android-in-the-background case it was written for: there the
    /// microphone stops for good. A Bluetooth helmet fails differently — it
    /// delivers in bursts, and a recording from one came back two thirds
    /// digital zero with a median silent run of 120 ms. Nothing warned,
    /// because no run reached two seconds, and nothing on screen said a word.
    ///
    /// So a ratio as well as a run. Two thirds of a rider's speech was being
    /// dropped and the only visible symptom was that tapping the helmet did
    /// not register — a tap that lands in a silent block does not exist.
    input_blocks: AtomicU64,
    input_silent_blocks: AtomicU64,
    /// The sample rate of the input stream the engine actually opened.
    ///
    /// **Which microphone the engine is on, as opposed to which one the
    /// platform says it is on.** Hands-free Bluetooth is 8 or 16 kHz and a
    /// built-in microphone is 48, so this one number settles a disagreement
    /// that was otherwise invisible: a rider reported "the microphone didn't
    /// really switch" and nothing on screen could confirm or deny it, because
    /// the route shown came from the platform's notification while the stream
    /// was bound to whatever device it opened with.
    ///
    /// The same reason the raw input peak exists: a measurement taken after
    /// the thing being debugged cannot exonerate it.
    input_rate: AtomicU32,
    /// Consecutive bit-exact-zero input samples while the devices are open.
    ///
    /// Reset by any sample that is not zero, so this only ever describes a
    /// stream that has stopped rather than a quiet room. See the input
    /// callback for what it recovers from.
    dead_input_frames: AtomicU64,
    /// Whether the input stream now open has ever delivered a non-zero sample.
    ///
    /// The guard that keeps [`Self::watch_for_dead_input`] from rebuilding in
    /// a loop. Cleared when a rebuild is asked for, so the next one cannot be
    /// asked for until the new stream has proved itself.
    input_ever_delivered: AtomicBool,
    /// Which microphone the platform says we are on. See [`record::Recorded`]
    /// for what the numbers mean; the core only carries it to the log.
    route: AtomicU8,
    /// Where every stage of the capture chain stands, as of the last block.
    chain: Mutex<ChainStatus>,

    /// What each stage of the capture chain cost, published once per block.
    ///
    /// Separate from [`Self::chain`] because it answers a different question
    /// and is reset on its own: `chain` is where the signal stands *now*, and
    /// this is where the time has gone since the last Reset.
    stage_timings: Mutex<StageTimings>,
    /// Set by the panel's Reset, consumed by the worker.
    ///
    /// A flag rather than clearing the published copy directly: the worker owns
    /// the running totals and re-publishes them every block, so zeroing the
    /// shared snapshot from another thread would be overwritten within 10 ms
    /// and the button would look broken.
    reset_stage_timings: AtomicBool,

    /// Whether a diagnostic recording is running.
    ///
    /// Duplicated from `recorder.is_some()` on purpose. The worker asks this
    /// question on every block and the answer is no almost always, so the
    /// common path is one relaxed load; the lock is only taken by a block that
    /// is actually going to be written. The two are kept in step by writing
    /// this flag inside the same critical section that installs or removes the
    /// recorder, so a stale `true` costs at most one wasted lock and a stale
    /// `false` at most one missing block at the very start.
    recording: AtomicBool,
    /// The recording in progress, if any.
    ///
    /// Off by default and never started by anything but an explicit request:
    /// this writes the rider's microphone to storage, and the only acceptable
    /// default for that is off.
    recorder: Mutex<Option<DiagnosticRecorder>>,
    /// Pre-rendered notification tones waiting to reach the output device.
    ///
    /// Rendering up front rather than synthesising in the worker keeps the cue
    /// intact even if the worker is busy, and makes a cue a single atomic
    /// action that cannot be half-played.
    cue_queue: Mutex<VecDeque<f32>>,

    /// The priority of whatever is in `cue_queue`, meaningful only while that
    /// queue is non-empty. See [`AudioShared::play_cue`].
    cue_priority: AtomicU8,
    /// A recording being played back in the diagnostics panel.
    ///
    /// Its own queue rather than the cue one: a cue clears whatever is there
    /// so a flapping connection cannot stack up tones, and doing that to a
    /// preview would cut it off every time something beeped.
    preview_queue: Mutex<VecDeque<f32>>,
    /// The way in to a second capture chain, for hearing a recording as the
    /// far end would.
    ///
    /// **A thread rather than a field, and not by choice**: `DfTract` holds
    /// `Rc`s, so a chain cannot be `Send` and cannot live in shared state at
    /// all. It turns out to be the better shape anyway — the model load is
    /// seconds on a low-end phone, and it now happens on a thread of its own
    /// instead of wherever the first caller came from.
    preview_tx: Mutex<Option<std::sync::mpsc::Sender<Vec<f32>>>>,
    /// Samples handed to that thread and not yet turned into output. Counted
    /// as still-to-be-heard, so the transport paces itself against the chain's
    /// latency instead of reading an empty queue and pushing the whole file.
    preview_inflight: AtomicUsize,
    /// Bumped on every reset, so a worker that is mid-block when a listener
    /// seeks cannot push what it was working on into the new position.
    preview_generation: AtomicU64,

    /// Copy of what was most recently handed to the output device, used as the
    /// echo canceller's reference.
    ///
    /// Filled by the output callback and drained by the worker at the same
    /// rate, so the queue's own depth approximates the device's output latency
    /// and the two stay roughly aligned. The adaptive filter absorbs whatever
    /// misalignment is left.
    echo_reference: Mutex<VecDeque<f32>>,

    /// Requested capture/playback devices, by name. `None` means system default.
    device_request: Mutex<(Option<String>, Option<String>)>,
    /// Bumped whenever `device_request` changes; the device thread watches this
    /// and rebuilds its streams, which is how devices switch without tearing
    /// down the sessions that feed this shared state.
    device_generation: AtomicU64,
}

/// A short tone played to signal something without needing the screen.
///
/// These exist because the app is normally in a rider's pocket or behind a
/// navigation app: a status change that is only visible is a status change that
/// gets missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCue {
    /// Falling two-tone — the connection dropped.
    Disconnected,
    /// Rising two-tone — the connection is back.
    Reconnected,
    /// Repeated soft double-beep while a connection is being established.
    Dialing,
    /// Someone else muted us.
    MutedByOther,
    /// Someone else unmuted us.
    UnmutedByOther,
    /// Someone else deafened us.
    DeafenedByOther,
    /// Someone else undeafened us.
    UndeafenedByOther,
    /// This channel will not carry our voice: the server is suppressing it.
    Suppressed,
    /// It will again.
    Unsuppressed,
    /// Push-to-talk pressed: a short crisp click, like keying a radio.
    TransmitStart,
    /// Push-to-talk released: the "roger beep" and squelch tail a walkie-talkie
    /// makes when you let go.
    TransmitEnd,
    /// Someone joined the channel.
    ParticipantJoined,
    /// Someone left it.
    ParticipantLeft,
    /// The first, second and third tap of a gesture, as a rising major triad.
    ///
    /// **Acknowledges *which* tap, which no other cue can.** The gesture cues
    /// say three taps were heard; they cannot say that two were and the third
    /// was not — the difference between "the feature is broken" and "tap a
    /// little harder", which has cost this project several rides to tell
    /// apart. One pitch per tap says it without a word.
    ///
    /// A rider asked for exactly this: *"3 rising bops, which would constitute
    /// a major chord if played together, one per each tap out of 3"*. B♭, D,
    /// F — chosen inside the 300–3400 Hz band a hands-free link carries, and
    /// off the frequencies every other cue here uses so none of them can be
    /// mistaken for a tap.
    TapOne,
    TapTwo,
    TapThree,
    /// One beat of the countdown while the hands-free profile is negotiated.
    ///
    /// **Re-triggered rather than rendered once**, because an SCO negotiation
    /// has no fixed duration — the legacy Android path allows up to four
    /// seconds — so a fixed-length pattern could not possibly end when capture
    /// becomes live. Playing one beat repeatedly makes the wait legible without
    /// promising when it ends, which a single long cue would do falsely.
    /// `play_cue`'s replace-the-queue behaviour is what makes repeating free.
    CaptureWaiting,
    /// The countdown resolving: capture is live, speak now.
    ///
    /// Ends on `TransmitStart`'s own pitch, so the pattern lands on the tone
    /// that already means "you are on air" and the grammar extends rather than
    /// competing with itself.
    CaptureLive,
    /// Capture released: the microphone is off, and it is safe to say anything.
    ///
    /// The mirror of [`AudioCue::CaptureLive`], descending through the same
    /// pitches and closing on `TransmitEnd`'s squelch. Short on purpose —
    /// there is no wait to fill, and the asymmetry carries the meaning: long
    /// and open-ended is *coming*, brief and decisive is *done*.
    ///
    /// **Must never play early.** A premature live cue costs a lost sentence; a
    /// premature stop cue puts a curse on the channel.
    CaptureStopped,
    /// Steady tone for checking the chosen output device.
    Test,
}

impl AudioCue {
    /// Segments as `(frequency_hz, milliseconds)`; frequency 0 is a gap.
    ///
    /// The vocabulary is consistent so it can be learned without a manual:
    /// falling means something was taken away, rising means it came back, and
    /// the number of tones tells you how big a deal it is — two for the
    /// microphone, three for hearing, which matters more. A figure said twice
    /// is urgent, and the two things it is used for are the two a rider
    /// cannot otherwise find out: being put on air by somebody else, and
    /// talking into a channel that is throwing the words away.
    fn segments(self) -> &'static [(f32, u32)] {
        match self {
            // Falling, so it reads as "something went wrong" without thinking.
            AudioCue::Disconnected => &[(880.0, 140), (0.0, 40), (440.0, 240)],
            // Rising, the mirror image.
            AudioCue::Reconnected => &[(523.25, 120), (0.0, 30), (783.99, 220)],
            // Deliberately unobtrusive: this plays every connection attempt,
            // including the automatic retries during a bad stretch of road.
            AudioCue::Dialing => &[(587.33, 90), (0.0, 90), (587.33, 90)],

            // Quieter and shorter than the connection cues, and deliberately
            // so: on a busy channel these fire often, and anything with the
            // weight of "you have been disconnected" would wear out fast.
            // Rising for an arrival, falling for a departure, which is the
            // same grammar the connection cues use.
            AudioCue::ParticipantJoined => &[(587.33, 55), (0.0, 20), (880.0, 75)],
            AudioCue::ParticipantLeft => &[(880.0, 55), (0.0, 20), (587.33, 75)],

            // The countdown's beat, and its resolution.
            //
            // Three pitches, used rising here and falling in `CaptureStopped`,
            // and all three sit inside the telephone band — this plays while
            // the headset is on hands-free, where CVSD gives roughly
            // 300–3400 Hz, so a tone above that would be perfectly audible on
            // a desk and missing on the bike.
            // **One tap, acknowledged.** A gesture cue says three taps were
            // heard; it cannot say that two were and the third was not, which
            // is the thing a rider actually needs while learning the gesture
            // or while somebody is working out why it does not fire. This is
            // the smallest sound that says "that one counted".
            //
            // **This was a 2 kHz click, and the comment here argued for the
            // click**: three in six hundred milliseconds, and "a pitched blip
            // at that spacing reads as a chirp rather than as three separate
            // acknowledgements". It does read as a chirp. That is now the
            // point — the chirp is the count, and a rider asked for it.
            //
            // Fifty-five milliseconds each: long enough to have a pitch,
            // short enough that two taps 80 ms apart (the gesture's minimum
            // gap) do not overlap.
            AudioCue::TapOne => &[(466.16, 55)],
            AudioCue::TapTwo => &[(587.33, 55)],
            AudioCue::TapThree => &[(698.46, 55)],
            AudioCue::CaptureWaiting => &[(660.0, 120), (0.0, 250)],
            // **The countdown is part of the cue, not merely what fills the
            // wait.** It used to be the rising pair alone, with the three
            // bops left to the waiting beat — which works over Bluetooth,
            // where negotiating an SCO link gives the beat time to fire, and
            // produces nothing at all on a phone speaker, where capture
            // starts in well under one beat. A rider on the speaker heard two
            // rising tones and reported never hearing the countdown.
            //
            // Two rising tones is also exactly what `Reconnected` is, a
            // perfect fifth lower, so what they did hear was indistinguishable
            // from the connection cue. The grammar was followed so faithfully
            // — rising means restored — that the two became the same gesture.
            // The three bops are what make this one recognisable as itself,
            // so they belong in the cue rather than in the circumstances.
            //
            // Over Bluetooth the waiting beat is the same 660 Hz, so a long
            // negotiation simply reads as a longer countdown resolving into
            // this one.
            AudioCue::CaptureLive => &[
                (660.0, 120),
                (0.0, 250),
                (660.0, 120),
                (0.0, 250),
                (660.0, 120),
                (0.0, 250),
                (988.0, 140),
                (0.0, 20),
                (1318.5, 230),
            ],
            // **The mirror of `CaptureLive`, and it has to be.** Three
            // descending tones plus a squelch was only a fifth longer than
            // `Disconnected`, which is also a falling figure — close enough
            // that a rider reported hearing the connection cue when capture
            // stopped. So this takes the same three-bop signature as its
            // sibling, reversed: the rise played backwards, then the
            // countdown walking away.
            //
            // The asymmetry the pair was designed around survives in the
            // rhythm rather than the length. These tones are shorter and the
            // gaps tighter than the countdown's, so the start reads as open
            // and waiting and this one as brisk and finished.
            AudioCue::CaptureStopped => &[
                (1318.5, 140),
                (0.0, 20),
                (988.0, 140),
                (0.0, 120),
                (660.0, 100),
                (0.0, 120),
                (660.0, 100),
                (0.0, 120),
                (660.0, 100),
                (0.0, 15),
                // The squelch `TransmitEnd` already uses to mean "I have
                // stopped transmitting". A rider who knows radios needs no
                // telling what this is.
                (-1.0, 60),
            ],

            AudioCue::MutedByOther => &[(659.25, 110), (0.0, 30), (440.0, 170)],
            // **The one cue that must never be mistaken for another.** Somebody
            // else has just made this rider's microphone live — in voice
            // activation or an open mic, they are being heard from this moment,
            // whatever they are saying. A single rising pair is the shape
            // `Reconnected` already has, a few semitones away, and a rider who
            // takes it for the link coming back has no idea they are on air.
            //
            // So the pair is said twice. It is still two tones in the grammar
            // above — this is about the microphone, not about hearing — and the
            // repetition is what makes it urgent rather than routine. It plays
            // for an admin's unmute too: the meaning is the same.
            AudioCue::UnmutedByOther => &[
                (440.0, 110),
                (0.0, 30),
                (659.25, 170),
                (0.0, 110),
                (440.0, 110),
                (0.0, 30),
                (659.25, 170),
            ],
            // **Falling, and said twice.** The server has decided this
            // rider may not speak here — they lack Speak permission in this
            // channel, or were moved into one where they do not have it — and
            // from that moment every word is discarded at the server with no
            // refusal, no disconnection and nothing on screen that knows.
            // Their own meter still moves, because the meter is measured
            // before the wire.
            //
            // So it is the urgent form: the one other cue that earns the
            // doubling is being put on air, and this is its mirror — the rider
            // believes they are being heard and is not.
            AudioCue::Suppressed => &[
                (659.25, 110),
                (0.0, 30),
                (440.0, 170),
                (0.0, 110),
                (659.25, 110),
                (0.0, 30),
                (440.0, 170),
            ],
            // Said once: nothing is at risk in this direction, the rider is
            // simply able to be heard again.
            AudioCue::Unsuppressed => &[(440.0, 110), (0.0, 30), (659.25, 170)],
            AudioCue::DeafenedByOther => &[
                (659.25, 100),
                (0.0, 30),
                (523.25, 100),
                (0.0, 30),
                (392.0, 200),
            ],
            AudioCue::UndeafenedByOther => &[
                (392.0, 100),
                (0.0, 30),
                (523.25, 100),
                (0.0, 30),
                (659.25, 200),
            ],

            // Keying a radio: one short, bright click. Brief on purpose — this
            // plays before every transmission, so anything longer would be in
            // the way within a minute of use.
            AudioCue::TransmitStart => &[(1318.5, 40)],
            // Letting go: the "roger beep" followed by a squelch tail. The
            // negative frequency is the noise marker; see `render_segments`.
            AudioCue::TransmitEnd => &[(1046.5, 90), (0.0, 15), (-1.0, 45)],

            AudioCue::Test => &[(440.0, 600)],
        }
    }

    /// Peak level for this cue.
    ///
    /// The transmit cues are quieter than the rest: they fire constantly, and
    /// something you hear on every press has to sit under the conversation
    /// rather than on top of it.
    fn amplitude(self) -> f32 {
        match self {
            AudioCue::TransmitStart | AudioCue::TransmitEnd => 0.12,
            // Someone coming or going is worth noticing, not worth
            // interrupting a sentence for, and on a busy channel it happens
            // often.
            AudioCue::ParticipantJoined | AudioCue::ParticipantLeft => 0.14,
            // These fire on every transition, and the waiting beat repeats for
            // as long as a negotiation takes — the one pattern here with real
            // potential to wear out a rider, so it sits with the transmit cues
            // rather than with the status ones.
            // Quieter than anything else here. It fires per tap, so it is the
            // most frequent sound the app makes, and it is an acknowledgement
            // rather than an announcement.
            // A little above the click it replaces: a tone at the same
            // amplitude reads quieter than a transient, and this one has to be
            // audible through a helmet at speed.
            AudioCue::TapOne | AudioCue::TapTwo | AudioCue::TapThree => 0.12,
            // Quiet, because it repeats for as long as a negotiation lasts
            // and is the one cue with real potential to irritate.
            AudioCue::CaptureWaiting => 0.12,
            // **Not quiet.** These fire once per transition and each answers
            // the only question the feature raises — am I live, am I off — so
            // they have to be heard over music and wind. They were 0.12,
            // little more than half the level of everything else, which is a
            // poor property for the two cues that most need to be unmistakable
            // and contributed to their being taken for the connection cues.
            AudioCue::CaptureLive | AudioCue::CaptureStopped => 0.22,
            _ => 0.22,
        }
    }

    /// How badly this cue needs to be heard, when two arrive together.
    ///
    /// **Mattered little until a cue got long.** Every cue here is 40–150 ms,
    /// so two colliding was rare enough that [`AudioShared::play_cue`]'s
    /// replace-the-queue could simply let the later one win. A cue that plays
    /// for as long as a profile transition takes changes that arithmetic: a
    /// participant joining mid-pattern becomes likely, and it is the least
    /// important thing this app has to say.
    ///
    /// Three levels, and the ordering is the whole of the rule — a cue replaces
    /// what is playing when its own priority is **greater than or equal** to
    /// the one playing. Equal still replaces, which keeps the behaviour that
    /// reason exists for: a flapping connection must not build a backlog.
    ///
    /// **A pair of cues must share a level**, and the first attempt at this got
    /// it wrong in a way `a_new_cue_replaces_any_pending_one` caught
    /// immediately. `Disconnected` was ranked above `Reconnected`, so a
    /// connection that dropped and came back played "lost" and then swallowed
    /// "restored" — leaving the rider believing they were still offline, which
    /// is worse than having heard neither. Every lost/restored pair in the
    /// grammar therefore sits at one level: the question "how badly does this
    /// need to be heard" has the same answer for both halves of a fact.
    fn priority(self) -> u8 {
        match self {
            // Informational, and the only things that should ever lose.
            //
            // The tap notes are here for a reason worth stating: they fire
            // while a gesture is being performed, which is exactly when the
            // capture cues are about to play. At any higher level the third
            // note would cut off the countdown it was leading into — and that
            // one is the answer, where the note was only the count.
            AudioCue::ParticipantJoined
            | AudioCue::ParticipantLeft
            | AudioCue::TapOne
            | AudioCue::TapTwo
            | AudioCue::TapThree => 0,
            // Losing the group, or having the microphone taken, is not
            // something to miss because somebody joined — and each is paired
            // with the cue that says it is over. `Test` is here because a rider
            // pressed a button and is waiting to hear it.
            AudioCue::Disconnected
            | AudioCue::Reconnected
            | AudioCue::MutedByOther
            | AudioCue::UnmutedByOther
            | AudioCue::DeafenedByOther
            | AudioCue::UndeafenedByOther
            // The capture cues are the pair this whole mechanism was added
            // for. `CaptureStopped` has the strongest claim of anything here: a
            // truncated waiting beat leaves a rider waiting, which is merely
            // annoying, while a truncated stop cue leaves them unsure whether
            // the microphone is off — the one question it exists to answer.
            | AudioCue::CaptureWaiting
            | AudioCue::CaptureLive
            | AudioCue::CaptureStopped
            | AudioCue::Test => 2,
            _ => 1,
        }
    }
}

/// Renders a cue to PCM at [`SAMPLE_RATE`].
///
/// Each segment is faded in and out over a few milliseconds; without that the
/// abrupt start and stop produce an audible click that is worse than the tone.
pub fn render_cue(cue: AudioCue) -> Vec<f32> {
    render_segments(cue.segments(), cue.amplitude())
}

/// Renders `(frequency_hz, milliseconds)` segments.
///
/// Frequency `0` is silence and a *negative* frequency is a burst of noise,
/// which is what gives the release cue its squelch tail — a pure tone alone
/// sounds like a doorbell rather than a radio.
fn render_segments(segments: &[(f32, u32)], amplitude: f32) -> Vec<f32> {
    let total: usize = segments
        .iter()
        .map(|&(_, millis)| (SAMPLE_RATE as u64 * millis as u64 / 1000) as usize)
        .sum();
    let mut out = Vec::with_capacity(total);
    // Deterministic, so a cue sounds identical every time and the tests can
    // assert on it.
    let mut rng: u32 = 0x9E37_79B9;

    for &(freq, millis) in segments {
        let n = (SAMPLE_RATE as u64 * millis as u64 / 1000) as usize;
        if n == 0 {
            continue;
        }
        // ~5 ms of ramp at each end, but never more than a third of the segment.
        let ramp = ((SAMPLE_RATE as usize / 200).min(n / 3)).max(1);
        for i in 0..n {
            let env = if i < ramp {
                i as f32 / ramp as f32
            } else if i >= n - ramp {
                (n - i) as f32 / ramp as f32
            } else {
                1.0
            };
            let s = if freq < 0.0 {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (rng >> 8) as f32 / 8_388_608.0 - 1.0
            } else if freq == 0.0 {
                0.0
            } else {
                (std::f32::consts::TAU * freq * i as f32 / SAMPLE_RATE as f32).sin()
            };
            out.push(s * env * amplitude);
        }
    }
    out
}

/// How long `"mw-preview"` keeps the second capture chain alive after the last
/// block before dropping the ~40 MB ONNX model and exiting.
const PREVIEW_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs previewed audio through a capture chain of its own.
///
/// Owns the chain outright, because `DfTract` holds `Rc`s and cannot be shared
/// between threads at all. Ends when the sender is dropped — which is what
/// [`AudioShared::preview_reset_chain`] does — when a newer generation has
/// taken over, or after [`PREVIEW_IDLE_TIMEOUT`] of inactivity.
fn preview_worker(
    shared: Arc<AudioShared>,
    rx: std::sync::mpsc::Receiver<Vec<f32>>,
    generation: u64,
) {
    preview_worker_with_timeout(shared, rx, generation, PREVIEW_IDLE_TIMEOUT);
}

fn preview_worker_with_timeout(
    shared: Arc<AudioShared>,
    rx: std::sync::mpsc::Receiver<Vec<f32>>,
    generation: u64,
    idle_timeout: Duration,
) {
    let mut chain: Option<PreviewChain> = None;
    let mut out: Vec<f32> = Vec::with_capacity(FRAME_SIZE * 8);

    loop {
        let input = match rx.recv_timeout(idle_timeout) {
            Ok(input) => input,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Drop the heavy Enhancer and CaptureProcessor outside the lock.
                chain = None;
                let mut guard = shared.preview_tx.lock();
                if shared.preview_generation.load(Ordering::Acquire) != generation
                    || !shared.is_running()
                {
                    break;
                }
                match rx.try_recv() {
                    Ok(input) => input,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        *guard = None;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                }
            }
        };
        let handed = input.len();
        // Checked before the work and again before the queue: a listener who
        // seeks while a block is in flight must not hear where they were.
        if shared.preview_generation.load(Ordering::Acquire) != generation {
            break;
        }
        let profile = shared.noise_profile();
        let active = chain.get_or_insert_with(|| PreviewChain::new(profile));
        active.set_profile(profile);
        out.clear();
        active.process(&input, &mut out);

        if shared.preview_generation.load(Ordering::Acquire) == generation {
            let mut q = shared.preview_queue.lock();
            let room = MAX_QUEUED_OUTPUT_SAMPLES.saturating_sub(q.len());
            let take = room.min(out.len());
            q.extend(out[..take].iter().copied());
        }
        // Whatever happened to it, it is no longer in flight. Leaving this
        // standing would leave the transport believing there was audio coming
        // and stop it feeding for the rest of the session.
        shared.preview_inflight.fetch_sub(
            handed.min(shared.preview_inflight.load(Ordering::Acquire)),
            Ordering::AcqRel,
        );
    }
}

/// Bounds on the user-adjustable gains, in dB.
pub const MIN_INPUT_GAIN_DB: f32 = -20.0;
pub const MAX_INPUT_GAIN_DB: f32 = 30.0;
pub const MIN_OUTPUT_VOLUME_DB: f32 = -40.0;
pub const MAX_OUTPUT_VOLUME_DB: f32 = 10.0;

impl AudioShared {
    fn new() -> Self {
        Self {
            capture_queue: Mutex::new(VecDeque::with_capacity(MAX_QUEUED_INPUT_SAMPLES)),
            playback_queue: Mutex::new(VecDeque::with_capacity(MAX_QUEUED_OUTPUT_SAMPLES)),
            monitor_queue: Mutex::new(VecDeque::new()),
            speakers: Mutex::new(HashMap::new()),
            transmitting: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            input_level: AtomicU32::new(0),
            output_level: AtomicU32::new(0),
            activation_threshold: AtomicU32::new(0),
            noise_floor: AtomicU32::new(0),
            speech_detected: AtomicBool::new(false),
            running: AtomicBool::new(true),
            work_pending: Mutex::new(false),
            work_ready: Condvar::new(),
            device_wake: Mutex::new(()),
            device_changed: Condvar::new(),
            audio_wanted: AtomicBool::new(false),
            tap_phone: Mutex::new(crate::audio::tap_phone::PhoneTapDetector::new()),
            tap_enabled: AtomicBool::new(false),
            tap_gestures: AtomicU64::new(0),
            // True, so every existing caller gets today's behaviour without
            // asking for it. See `capture_wanted`.
            capture_wanted: AtomicBool::new(true),
            reopen_pending: AtomicBool::new(false),
            platform_interrupted: AtomicBool::new(false),
            interruption_playout_epoch: AtomicU64::new(0),
            capture_ticks: AtomicU64::new(0),
            playing_speakers: AtomicU32::new(0),
            jitter_target_frames: AtomicUsize::new(DEFAULT_TARGET_FRAMES),
            open_outcome: Mutex::new(None),
            open_settled: Condvar::new(),
            input_gain_db: AtomicI32::new(0),
            output_volume_db: AtomicI32::new(0),
            monitor: AtomicBool::new(false),
            echo_cancellation: AtomicBool::new(true),
            feedback_mode: AtomicU8::new(0),
            dehiss_mode: AtomicU8::new(0),
            transmit_mode: AtomicU8::new(0),
            noise_profile: AtomicU8::new(0),
            blocks_processed: AtomicU64::new(0),
            spectrum_until: AtomicU64::new(0),
            spectrum: Mutex::new(None),
            waveform_until: AtomicU64::new(0),
            waveform: Mutex::new(None),
            route: AtomicU8::new(0),
            input_peak_bits: AtomicU32::new(0),
            input_clipped: AtomicU64::new(0),
            input_blocks: AtomicU64::new(0),
            input_silent_blocks: AtomicU64::new(0),
            input_rate: AtomicU32::new(0),
            dead_input_frames: AtomicU64::new(0),
            input_ever_delivered: AtomicBool::new(false),
            chain: Mutex::new(ChainStatus::default()),
            stage_timings: Mutex::new(StageTimings::default()),
            reset_stage_timings: AtomicBool::new(false),
            recording: AtomicBool::new(false),
            recorder: Mutex::new(None),
            normalise_levels: AtomicBool::new(true),
            reverb_enabled: AtomicBool::new(true),
            reverb: Mutex::new(Reverb::new(REVERB_DECAY_SECS, REVERB_WET)),
            concealed_frames: AtomicU64::new(0),
            decoded_frames: AtomicU64::new(0),
            inbound_loss_pct: AtomicU32::new(0),
            loss_mark: Mutex::new((0, 0)),
            bandwidth_cap_bps: AtomicU32::new(0),
            preferred_bitrate_bps: AtomicU32::new(super::adaptive::AUTO_START_BPS),
            bitrate_mode: Mutex::new((BitrateMode::Auto, AutoBitrate::default())),
            encoder_bitrate_bps: AtomicU32::new(super::adaptive::AUTO_START_BPS),
            underrun_samples: AtomicU64::new(0),
            capture_dropped_samples: AtomicU64::new(0),
            active_speakers: AtomicU32::new(0),
            cue_queue: Mutex::new(VecDeque::new()),
            cue_priority: AtomicU8::new(0),
            preview_queue: Mutex::new(VecDeque::new()),
            preview_tx: Mutex::new(None),
            preview_inflight: AtomicUsize::new(0),
            preview_generation: AtomicU64::new(0),
            echo_reference: Mutex::new(VecDeque::new()),
            device_request: Mutex::new((None, None)),
            device_generation: AtomicU64::new(0),
        }
    }

    /// Sets microphone gain in dB, clamped to the supported range.
    pub fn set_input_gain_db(&self, db: f32) {
        let v = db.clamp(MIN_INPUT_GAIN_DB, MAX_INPUT_GAIN_DB);
        self.input_gain_db
            .store((v * 100.0) as i32, Ordering::Relaxed);
    }

    pub fn input_gain_db(&self) -> f32 {
        self.input_gain_db.load(Ordering::Relaxed) as f32 / 100.0
    }

    /// Sets playback volume in dB, clamped to the supported range.
    pub fn set_output_volume_db(&self, db: f32) {
        let v = db.clamp(MIN_OUTPUT_VOLUME_DB, MAX_OUTPUT_VOLUME_DB);
        self.output_volume_db
            .store((v * 100.0) as i32, Ordering::Relaxed);
    }

    pub fn output_volume_db(&self) -> f32 {
        self.output_volume_db.load(Ordering::Relaxed) as f32 / 100.0
    }

    /// Enables loopback monitoring, so the user hears their own processed voice.
    pub fn set_monitor(&self, on: bool) {
        self.monitor.store(on, Ordering::Relaxed);
        if !on {
            self.monitor_queue.lock().clear();
        }
    }

    pub fn is_monitoring(&self) -> bool {
        self.monitor.load(Ordering::Relaxed)
    }

    /// `(output underruns, capture drops)` in samples since start.
    pub fn glitch_counts(&self) -> (u64, u64) {
        (
            self.underrun_samples.load(Ordering::Relaxed),
            self.capture_dropped_samples.load(Ordering::Relaxed),
        )
    }

    pub fn reset_glitch_counts(&self) {
        self.underrun_samples.store(0, Ordering::Relaxed);
        self.capture_dropped_samples.store(0, Ordering::Relaxed);
    }

    /// What each stage of the capture chain has been costing.
    pub fn stage_timings(&self) -> StageTimings {
        self.stage_timings
            .try_lock()
            .map(|t| *t)
            .unwrap_or_default()
    }

    /// Publishes the running totals. Once per block, from the worker.
    pub fn publish_stage_timings(&self, timings: StageTimings) {
        if let Some(mut slot) = self.stage_timings.try_lock() {
            *slot = timings;
        }
    }

    pub fn reset_stage_timings(&self) {
        self.reset_stage_timings.store(true, Ordering::Relaxed);
    }

    /// Whether a reset was asked for since this was last called.
    pub fn take_stage_timings_reset(&self) -> bool {
        self.reset_stage_timings.swap(false, Ordering::Relaxed)
    }

    /// How much captured audio is waiting for the worker, in milliseconds.
    ///
    /// The consequence rather than a cost: a backlog that climbs is a chain
    /// that cannot keep up, and it says so before a single sample is dropped.
    pub fn capture_backlog_ms(&self) -> f32 {
        self.capture_queue
            .try_lock()
            .map_or(0.0, |q| q.len() as f32 * 1000.0 / SAMPLE_RATE as f32)
    }

    /// Current level per speaker, keyed by [`stream_key`].
    ///
    /// Reported from the audio rather than the roster: the server never says
    /// who is talking, so it is only knowable from what actually arrives.
    pub fn speaker_levels(&self) -> Vec<(u64, f32)> {
        self.speakers
            .lock()
            .iter()
            .map(|(key, buf)| (*key, buf.level_db()))
            .collect()
    }

    /// `(gaps concealed, deepest jitter buffer in frames)` across speakers.
    ///
    /// The buffer depth is worth surfacing: it grows itself when the link is
    /// jittery, so a number well above the default says the network is
    /// struggling even while the audio still sounds fine.
    pub fn loss_summary(&self) -> (u64, usize) {
        let speakers = self.speakers.lock();
        let losses = speakers.values().map(|b| b.loss_events()).sum();
        let depth = speakers
            .values()
            .map(|b| b.target_frames())
            .max()
            .unwrap_or(0);
        (losses, depth)
    }

    /// Updates the inbound loss estimate from the cumulative frame counters.
    ///
    /// Deliberately not every mixer round. A round hands out one frame, so the
    /// instantaneous rate is 0% or 100% and an average of those is a coin-flip
    /// estimate that would have the encoder reconfiguring itself constantly.
    /// Nothing is measured until a window's worth of frames has gone by.
    fn note_inbound_loss(&self, invented: u64, decoded: u64) {
        let mut mark = self.loss_mark.lock();
        let dropped = invented.saturating_sub(mark.0);
        let played = decoded.saturating_sub(mark.1);
        let total = dropped + played;
        if total < LOSS_WINDOW_FRAMES {
            return;
        }
        *mark = (invented, decoded);
        drop(mark);

        let observed = dropped as f32 / total as f32 * 100.0;
        let previous = self.inbound_loss_pct.load(Ordering::Relaxed) as f32;
        // Rises quickly and falls slowly. Kept as a smoothed loss estimate for
        // diagnostics and any future ceiling; FEC protection itself is pinned
        // at 100% (`MIN_PROTECTION_PCT = MAX_PROTECTION_PCT = 100`).
        let glide = if observed > previous { 0.5 } else { 0.15 };
        let next = previous + (observed - previous) * glide;
        self.inbound_loss_pct
            .store(next.round().clamp(0.0, 100.0) as u32, Ordering::Relaxed);
    }

    /// Loss the receive side is currently seeing, in percent.
    pub fn inbound_loss_percent(&self) -> u8 {
        self.inbound_loss_pct.load(Ordering::Relaxed).min(100) as u8
    }

    /// Sets the tightest bandwidth allowance to fit inside, 0 for none.
    ///
    /// One encoder feeds every connection, so this is the *smallest* allowance
    /// among the servers the rider is on — being generous to the looser one
    /// would have the server with the tighter budget dropping their voice.
    pub fn set_bandwidth_cap(&self, bps: u32) {
        self.bandwidth_cap_bps.store(bps, Ordering::Relaxed);
    }

    /// The allowance currently being fitted into, if any.
    pub fn bandwidth_cap_bps(&self) -> Option<u32> {
        match self.bandwidth_cap_bps.load(Ordering::Relaxed) {
            0 => None,
            bps => Some(bps),
        }
    }

    /// What the encoder should be set to right now, and why.
    pub fn bitrate_budget(&self) -> super::bandwidth::Budget {
        super::bandwidth::fit(self.bandwidth_cap_bps(), self.preferred_bitrate_bps())
    }

    /// Sets what to send when no server caps it, from the rider's quality.
    pub fn set_quality(&self, quality: Quality) {
        self.set_bitrate_mode(BitrateMode::Fixed(quality.bitrate() as u32));
    }

    /// Fixes the bitrate, or hands it to the link. A server's cap still
    /// applies on top of either — see [`Self::bitrate_budget`].
    ///
    /// The rate is published while the mode lock is held, here and in
    /// [`Self::report_link`], so an Auto update already in flight cannot land
    /// after a rider's fixed choice and stay in force.
    pub fn set_bitrate_mode(&self, mode: BitrateMode) {
        let mut m = self.bitrate_mode.lock();
        m.0 = mode;
        let bps = match mode {
            BitrateMode::Fixed(bps) => bps,
            BitrateMode::Auto => m.1.bps(),
        };
        self.set_preferred_bitrate(bps);
    }

    /// The mode last set by [`Self::set_bitrate_mode`].
    pub fn bitrate_mode(&self) -> BitrateMode {
        self.bitrate_mode.lock().0
    }

    /// Hands "Auto" the latest account of our outgoing link.
    ///
    /// Called by the session layer whenever a server reports on our own
    /// connection. A fixed choice ignores rate changes, but switching to Auto
    /// must immediately respect an already-active TCP ceiling.
    pub fn report_link(&self, link: LinkReport) -> u32 {
        let mut m = self.bitrate_mode.lock();
        let now = Instant::now();
        let bps = match m.0 {
            BitrateMode::Fixed(bps) => {
                m.1.note_transport(now, link.tunnelled);
                return bps;
            }
            BitrateMode::Auto => m.1.update(now, link),
        };
        self.set_preferred_bitrate(bps);
        bps
    }

    fn set_preferred_bitrate(&self, bps: u32) {
        self.preferred_bitrate_bps.store(bps, Ordering::Relaxed);
        // Until the worker applies a cap, this is also what the encoder runs
        // at, and the interface should not report the default meanwhile.
        if self.bandwidth_cap_bps().is_none() {
            self.note_encoder_bitrate(bps);
        }
    }

    /// What would be sent if no server capped it.
    pub fn preferred_bitrate_bps(&self) -> u32 {
        self.preferred_bitrate_bps.load(Ordering::Relaxed)
    }

    /// What the encoder is set to, as the worker last applied it.
    pub fn encoder_bitrate_bps(&self) -> u32 {
        self.encoder_bitrate_bps.load(Ordering::Relaxed)
    }

    fn note_encoder_bitrate(&self, bps: u32) {
        self.encoder_bitrate_bps.store(bps, Ordering::Relaxed);
    }

    /// Expected packet-loss protection the encoder should use, in percent.
    ///
    /// Pinned at 100% (`MIN_PROTECTION_PCT = MAX_PROTECTION_PCT = 100`) rather
    /// than adapting dynamically to [`Self::inbound_loss_percent`]; see
    /// [`MIN_PROTECTION_PCT`] for the measurements behind this.
    pub fn protection_percent(&self) -> u8 {
        let loss = self.inbound_loss_percent();
        let stepped = (loss.saturating_add(PROTECTION_STEP / 2) / PROTECTION_STEP)
            .saturating_mul(PROTECTION_STEP);
        stepped.clamp(MIN_PROTECTION_PCT, MAX_PROTECTION_PCT)
    }

    /// `(invented, decoded)` frames of incoming audio.
    pub fn frame_counts(&self) -> (u64, u64) {
        (
            self.concealed_frames.load(Ordering::Relaxed),
            self.decoded_frames.load(Ordering::Relaxed),
        )
    }

    pub fn set_reverb(&self, on: bool) {
        let was = self.reverb_enabled.swap(on, Ordering::Relaxed);
        if was != on {
            // Otherwise switching it back on replays a tail from whatever was
            // being said when it was switched off.
            self.reverb.lock().reset();
        }
    }

    pub fn reverb_enabled(&self) -> bool {
        self.reverb_enabled.load(Ordering::Relaxed)
    }

    pub fn set_normalise_levels(&self, on: bool) {
        self.normalise_levels.store(on, Ordering::Relaxed);
    }

    /// How much audio to hold before playing it, in milliseconds.
    ///
    /// Stored in frames, because that is the unit the buffers work in and
    /// rounding once here beats rounding on every mixer pass.
    pub fn set_jitter_buffer_ms(&self, ms: u32) {
        let frames = ((ms as usize + 10) / 20).clamp(MIN_TARGET_FRAMES, MAX_TARGET_FRAMES);
        self.jitter_target_frames.store(frames, Ordering::Relaxed);
    }

    pub fn jitter_buffer_ms(&self) -> u32 {
        (self.jitter_target_frames.load(Ordering::Relaxed) * 20) as u32
    }

    pub fn normalise_levels_enabled(&self) -> bool {
        self.normalise_levels.load(Ordering::Relaxed)
    }

    pub fn set_transmit_mode(&self, mode: TransmitMode) {
        self.transmit_mode.store(
            match mode {
                TransmitMode::VoiceActivity => 0u8,
                TransmitMode::PushToTalk => 1,
                TransmitMode::Continuous => 2,
            },
            Ordering::Relaxed,
        );
    }

    pub fn transmit_mode(&self) -> TransmitMode {
        match self.transmit_mode.load(Ordering::Relaxed) {
            1 => TransmitMode::PushToTalk,
            2 => TransmitMode::Continuous,
            _ => TransmitMode::VoiceActivity,
        }
    }

    /// How long an ask keeps the analyser running, in capture blocks.
    ///
    /// 50 blocks is half a second. Long enough that a caller polling at any
    /// sane rate never sees a gap, short enough that a caller which stops —
    /// for any reason, including ones nobody thought of — is not paid for.
    pub const SPECTRUM_ARM_BLOCKS: u64 = 50;

    /// How long an ask keeps the classifier's window being collected.
    ///
    /// 500 blocks is five seconds, ten times the analyser's, because the
    /// reader polls on the model's cadence rather than the screen's. Collecting
    /// is cheap — a mean of three and a store, per sample — so the cost of
    /// being generous here is small, and the cost of being mean is a window
    /// that is never whole when the model asks for it.
    pub const WAVEFORM_ARM_BLOCKS: u64 = 500;

    /// Asks for the analyser to keep running, and returns the latest frame.
    ///
    /// The ask and the read are one call on purpose. Two calls would let a
    /// caller read without asking, and a spectrum that is being read but not
    /// armed goes stale silently — on screen, indistinguishable from silence.
    pub fn take_spectrum(&self) -> Option<SpectrumFrame> {
        let now = self.blocks_processed.load(Ordering::Relaxed);
        self.spectrum_until
            .store(now + Self::SPECTRUM_ARM_BLOCKS, Ordering::Relaxed);
        // Never blocks the caller: this runs on whatever thread the interface
        // asked from, and the worker must not be able to stall it.
        self.spectrum.try_lock().and_then(|f| *f)
    }

    /// Whether the analyser should run for the block at `index`.
    pub fn spectrum_wanted(&self, index: u64) -> bool {
        self.spectrum_until.load(Ordering::Relaxed) > index
    }

    /// Asks for the classifier's window to keep being collected, and returns
    /// the latest one.
    ///
    /// Armed for longer than the spectrum — 5 seconds against half a second —
    /// because the reader's cadence is the model's, and running a neural
    /// network more often than the thing it describes changes would be the
    /// battery cost this design exists to avoid. Long enough that a poll every
    /// few seconds keeps it alive; short enough that a screen going off stops
    /// it well inside a ride.
    pub fn take_waveform(&self) -> Option<Box<WaveformFrame>> {
        let now = self.blocks_processed.load(Ordering::Relaxed);
        self.waveform_until
            .store(now + Self::WAVEFORM_ARM_BLOCKS, Ordering::Relaxed);
        self.waveform.try_lock().and_then(|mut f| f.take())
    }

    /// Whether the classifier's window should be collected for block `index`.
    pub fn waveform_wanted(&self, index: u64) -> bool {
        self.waveform_until.load(Ordering::Relaxed) > index
    }

    /// Publishes a window. Dropped rather than waited for, like the spectrum.
    pub fn publish_waveform(&self, frame: Box<WaveformFrame>) {
        if let Some(mut slot) = self.waveform.try_lock() {
            *slot = Some(frame);
        }
    }

    /// Records the loudest sample in a block, and any that reached full scale.
    ///
    /// A running maximum rather than the last block's: a peak that appears for
    /// one block in a hundred is exactly what a rider needs to be told about,
    /// and a display that only ever showed the newest block would hide it.
    /// Cleared by [`Self::reset_input_peak`], which the panel's Reset calls.
    pub fn note_input_peak(&self, peak: f32, clipped: u32) {
        let bits = peak.to_bits();
        let mut current = self.input_peak_bits.load(Ordering::Relaxed);
        while f32::from_bits(current) < peak {
            match self.input_peak_bits.compare_exchange_weak(
                current,
                bits,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(seen) => current = seen,
            }
        }
        if clipped > 0 {
            self.input_clipped
                .fetch_add(clipped as u64, Ordering::Relaxed);
        }
    }

    /// Rebuilds the streams if the input has stopped delivering anything.
    ///
    /// **Digital silence while the devices are open is a dead stream, and
    /// nothing else.** A real microphone in a silent room sits tens of
    /// decibels above bit-exact zero, so there is no ambiguity to guard
    /// against and no threshold to tune.
    ///
    /// Called from the input callback rather than the worker, because the
    /// worker is not fed at all while listening — which is the state pocket
    /// mode spends its time in, and exactly where the fault was reported.
    ///
    /// **What it recovers from is written in `AudioSession.swift`'s own
    /// words**: "deactivating stops the audio unit and interrupts the stream
    /// the engine has open on it". That happens on every tap-to-stop on a
    /// Bluetooth route, and nothing told the engine — so the microphone *and*
    /// the speaker were dead from then on, which a rider reported as capture
    /// stopping and then nothing at all: no cue, and no taps heard on either
    /// microphone.
    ///
    /// A backstop rather than the mechanism. The platform now says when it has
    /// rebuilt its session, which is immediate and certain; this catches the
    /// causes nobody has thought of, which on this feature has been most of
    /// them.
    pub fn watch_for_dead_input(&self, block: &[f32]) {
        if !self.audio_wanted() {
            return;
        }
        if block.iter().any(|s| *s != 0.0) {
            self.dead_input_frames.store(0, Ordering::Relaxed);
            self.input_ever_delivered.store(true, Ordering::Relaxed);
            return;
        }
        // **Only a stream that was working and then stopped.**
        //
        // This shipped without the test and looped: a rebuild hands back a
        // stream that needs a moment to deliver, that moment is silence, the
        // silence asks for another rebuild, and so on. A rider heard it at
        // once — music "horribly choppy with volume oscillation", which is a
        // session being reconfigured over and over, ducking and unducking as
        // it goes.
        //
        // Requiring evidence that *this* stream ever delivered closes it with
        // no timer and no cooldown to tune: a reopen clears the flag, so the
        // next reopen cannot be asked for until real audio has arrived, and
        // real audio arriving is proof there is nothing to recover from. A
        // stream that comes up dead is not this mechanism's problem — the
        // platform says when it has rebuilt its session, and that is the path
        // for a device that was never alive.
        if !self.input_ever_delivered.load(Ordering::Relaxed) {
            return;
        }
        let dead = self
            .dead_input_frames
            .fetch_add(block.len() as u64, Ordering::Relaxed)
            + block.len() as u64;
        if dead >= DEAD_INPUT_SAMPLES {
            self.dead_input_frames.store(0, Ordering::Relaxed);
            self.input_ever_delivered.store(false, Ordering::Relaxed);
            self.request_reopen();
        }
    }

    /// Counts one delivered capture block, and whether it was digital silence.
    pub fn note_input_block(&self, silent: bool) {
        self.input_blocks.fetch_add(1, Ordering::Relaxed);
        if silent {
            self.input_silent_blocks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The rate of the input stream the engine has open, or 0 if none.
    pub fn input_rate(&self) -> u32 {
        self.input_rate.load(Ordering::Relaxed)
    }

    pub fn set_input_rate(&self, hz: u32) {
        self.input_rate.store(hz, Ordering::Relaxed);
    }

    /// Blocks delivered, and how many were bit-exact zero.
    pub fn input_silence(&self) -> (u64, u64) {
        (
            self.input_blocks.load(Ordering::Relaxed),
            self.input_silent_blocks.load(Ordering::Relaxed),
        )
    }

    /// The loudest input sample seen, and how many have hit full scale.
    pub fn input_peak(&self) -> (f32, u64) {
        (
            f32::from_bits(self.input_peak_bits.load(Ordering::Relaxed)),
            self.input_clipped.load(Ordering::Relaxed),
        )
    }

    pub fn reset_input_peak(&self) {
        self.input_peak_bits.store(0, Ordering::Relaxed);
        self.input_clipped.store(0, Ordering::Relaxed);
        self.input_blocks.store(0, Ordering::Relaxed);
        self.input_silent_blocks.store(0, Ordering::Relaxed);
    }

    /// Publishes a frame. Silently drops it if the reader holds the lock,
    /// which costs one frame at 33 Hz and never costs the worker a wait.
    pub fn publish_spectrum(&self, frame: SpectrumFrame) {
        if let Some(mut slot) = self.spectrum.try_lock() {
            *slot = Some(frame);
        }
    }

    /// Advances the block counter and returns the index of the block about to
    /// be processed.
    pub fn next_block_index(&self) -> u64 {
        self.blocks_processed.fetch_add(1, Ordering::Relaxed)
    }

    /// Where the capture chain stood as of the last block.
    ///
    /// Free to ask for, and always current: unlike the spectrum this is written
    /// every block whether or not anybody is looking.
    pub fn chain_status(&self) -> ChainStatus {
        self.chain.try_lock().map(|c| *c).unwrap_or_default()
    }

    /// Publishes where the chain stands. Called once per block by the worker.
    pub fn publish_chain_status(&self, status: ChainStatus) {
        if let Some(mut slot) = self.chain.try_lock() {
            *slot = status;
        }
    }

    /// Starts writing capture and decisions into `dir`.
    ///
    /// Starting one while another runs stops the first, rather than refusing:
    /// the rider's mental model is a switch, and a switch that silently does
    /// nothing because of state they cannot see is worse than a restart.
    pub fn start_diagnostic_recording(&self, dir: &Path, tag: &str) -> std::io::Result<()> {
        let recorder = DiagnosticRecorder::start(dir, tag, SAMPLE_RATE)?;
        let mut slot = self.recorder.lock();
        // Dropping the old one here flushes and joins it, inside the lock, so
        // two sessions can never be writing the same directory at once.
        *slot = Some(recorder);
        self.recording.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Stops the recording and waits for the last file to be closed.
    ///
    /// Returns how many blocks storage could not keep up with, which is the
    /// only thing about the result that cannot be read off the files.
    pub fn stop_diagnostic_recording(&self) -> u64 {
        // Cleared first: the worker checks this without the lock, and clearing
        // it first means the worst case is a block that finds no recorder,
        // rather than one that blocks behind the flush below.
        self.recording.store(false, Ordering::Relaxed);
        let mut slot = self.recorder.lock();
        match slot.take() {
            Some(rec) => {
                let dropped = rec.dropped_blocks();
                drop(rec); // flushes and joins the writer thread
                dropped
            }
            None => 0,
        }
    }

    pub fn is_diagnostic_recording(&self) -> bool {
        self.recording.load(Ordering::Relaxed)
    }

    /// Where the recording is and how it is doing, for the diagnostics panel.
    pub fn diagnostic_recording_state(&self) -> RecordingState {
        match self.recorder.try_lock() {
            Some(slot) => match slot.as_ref() {
                Some(rec) => RecordingState {
                    active: true,
                    dropped_blocks: rec.dropped_blocks(),
                    directory: rec.directory().to_string_lossy().into_owned(),
                },
                None => RecordingState::default(),
            },
            // Contended only while a session is being started or stopped.
            // Reporting the flag alone for one frame beats blocking the
            // interface thread behind a file flush.
            None => RecordingState {
                active: self.is_diagnostic_recording(),
                ..RecordingState::default()
            },
        }
    }

    /// Hands one block to the recorder, if one is running.
    fn record_block(&self, block: Recorded) {
        if !self.recording.load(Ordering::Relaxed) {
            return;
        }
        if let Some(slot) = self.recorder.try_lock() {
            if let Some(rec) = slot.as_ref() {
                rec.push(block);
            }
        }
    }

    pub fn set_noise_profile(&self, profile: NoiseProfile) {
        self.noise_profile.store(
            match profile {
                NoiseProfile::Off => 0u8,
                NoiseProfile::Light => 1,
                NoiseProfile::Standard => 2,
                NoiseProfile::Helmet => 3,
                NoiseProfile::Auto => 4,
            },
            Ordering::Relaxed,
        );
    }

    pub fn noise_profile(&self) -> NoiseProfile {
        match self.noise_profile.load(Ordering::Relaxed) {
            1 => NoiseProfile::Light,
            2 => NoiseProfile::Standard,
            3 => NoiseProfile::Helmet,
            4 => NoiseProfile::Auto,
            _ => NoiseProfile::Off,
        }
    }

    /// Which de-hissing method the capture loop should apply, if any.
    /// Tells the recorder which microphone this is.
    ///
    /// Set by the platform when the audio session comes up and whenever the
    /// route changes under it — a headset connected mid-ride is a different
    /// microphone from the one the recording started on, and a single value in
    /// a header could not say so.
    /// Asks Android's capture path for the telephony preset.
    ///
    /// **What it buys is exclusivity, not quality.** From Android 10 two apps
    /// may capture at once, the loser is handed digital silence rather than an
    /// error, and only `VOICE_COMMUNICATION` and `CAMCORDER` are treated as
    /// privacy sensitive — the presets that stop the second app. On the default
    /// `VOICE_RECOGNITION`, a navigation app listening for voice commands can
    /// take the microphone with nothing in the stream to say so.
    ///
    /// **What it costs is unmeasured and may be large.** The same preset
    /// switches on the device's own echo cancellation, noise suppression and
    /// gain control on most phones, and this chain runs all three itself —
    /// `CLAUDE.md` records the hardware canceller fighting ours as a known
    /// hazard. `super::coupling` exists to answer that on a real device: play
    /// the test tone, stay quiet, and read the echo returned under each
    /// setting. Beyond about 40 dB nothing acoustic explains it and the
    /// platform is cancelling underneath us.
    ///
    /// So it is off by default and stays off until somebody has looked.
    ///
    /// Read when the input stream is built, so it takes effect on the next
    /// device open rather than the next block; the caller restarts the audio.
    /// Nothing anywhere else, and a no-op off Android.
    pub fn set_voice_communication(&self, on: bool) {
        #[cfg(target_os = "android")]
        {
            // `AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION`, from the NDK's
            // `AAudio.h`. Zero means "leave the default alone" and is not a
            // preset — see the vendored `cpal`'s `PATCH.md`.
            const VOICE_COMMUNICATION: i32 = 7;
            cpal::ANDROID_INPUT_PRESET
                .store(if on { VOICE_COMMUNICATION } else { 0 }, Ordering::Relaxed);
        }
        #[cfg(not(target_os = "android"))]
        let _ = on;
    }

    /// Records which microphone the platform says we are on, for the log.
    ///
    /// **A number, and deliberately nothing more.** The engine does have to
    /// follow the route — the sample rate is read once in
    /// `build_input_stream` and baked into a resampler, and hands-free
    /// Bluetooth is 8 or 16 kHz where a built-in microphone is 48 — but this
    /// is the wrong place to notice it.
    ///
    /// It was briefly made to request a rebuild whenever the code changed, and
    /// that failed twice over. The code is read one line after the category is
    /// set, when the route has by definition not settled, so it frequently
    /// reports the old value and the rebuild never happens; and when it does
    /// fire, it fires in the middle of the platform's own transition, which is
    /// the worst available moment — a rider heard that as music turning
    /// choppy with the volume oscillating. Both are the same mistake
    /// `CaptureReconciler` exists to prevent: deciding on an observed property
    /// at the one moment it cannot be trusted.
    ///
    /// What follows the route instead is commanded. The platform says when it
    /// has rebuilt its session — `audio_session_rebuilt` in the FFI — and
    /// [`Self::watch_for_dead_input`] is the backstop for anything that does
    /// not say.
    pub fn set_route(&self, code: u8) {
        self.route.store(code, Ordering::Relaxed);
    }

    pub fn route(&self) -> u8 {
        self.route.load(Ordering::Relaxed)
    }

    pub fn set_dehiss_mode(&self, mode: DehissMode) {
        self.dehiss_mode.store(
            match mode {
                DehissMode::Off => 0,
                DehissMode::Expander => 1,
                DehissMode::Spectral => 2,
            },
            Ordering::Relaxed,
        );
    }

    pub fn dehiss_mode(&self) -> u8 {
        self.dehiss_mode.load(Ordering::Relaxed)
    }

    pub fn set_feedback_mode(&self, mode: FeedbackMode) {
        let code = match mode {
            FeedbackMode::Off => 0u8,
            FeedbackMode::Duck => 1,
            FeedbackMode::HowlGuard => 2,
            FeedbackMode::Residual => 3,
        };
        self.feedback_mode.store(code, Ordering::Relaxed);
    }

    pub fn feedback_mode(&self) -> FeedbackMode {
        match self.feedback_mode.load(Ordering::Relaxed) {
            1 => FeedbackMode::Duck,
            2 => FeedbackMode::HowlGuard,
            3 => FeedbackMode::Residual,
            _ => FeedbackMode::Off,
        }
    }

    pub fn set_echo_cancellation(&self, on: bool) {
        self.echo_cancellation.store(on, Ordering::Relaxed);
    }

    pub fn echo_cancellation_enabled(&self) -> bool {
        self.echo_cancellation.load(Ordering::Relaxed)
    }

    /// Queues a notification tone.
    ///
    /// Cues bypass the deafen flag deliberately: "the connection dropped" is
    /// exactly the thing a deafened user still needs to know.
    ///
    /// **A cue is dropped rather than deferred when something more important is
    /// playing.** See [`AudioCue::priority`]. Dropped, because a pending queue
    /// is the backlog the replace below exists to prevent — it would grow
    /// output latency monotonically on a flapping connection.
    ///
    /// The emptiness check is the whole of the safety argument, and it is why
    /// the priority can be a plain atomic rather than living under this lock.
    /// Read on its own, a priority left set by a cue that has long since
    /// finished would silently swallow everything quieter for the rest of the
    /// session — inaudibly, and from a state no test would think to construct.
    /// An empty queue means nothing is playing, whatever the atomic says, and
    /// that is checked here while the lock is held.
    pub fn play_cue(&self, cue: AudioCue) {
        let pcm = render_cue(cue);
        let mut q = self.cue_queue.lock();
        if !q.is_empty() && cue.priority() < self.cue_priority.load(Ordering::Relaxed) {
            return;
        }
        // Replace rather than append: a flapping connection would otherwise
        // queue a backlog of tones that keeps playing long after it settles.
        q.clear();
        q.extend(pcm);
        self.cue_priority.store(cue.priority(), Ordering::Relaxed);
    }

    /// Says, on connecting, that capture is off until the rider taps — and how
    /// many times.
    ///
    /// **Required rather than decorative.** In the tap-driven mode capture
    /// starts off, so without this the first thing a rider does is talk into a
    /// microphone that is not there.
    ///
    /// The pattern is `taps` beats of [`AudioCue::CaptureWaiting`]'s pitch, so
    /// one cue answers both questions a rider has on connecting — tap mode is
    /// on, and it is set to three — and rehearses the rhythm they are about to
    /// perform, which teaches the gesture without a word of documentation.
    /// Generated rather than written down, because the count is a setting.
    pub fn play_tap_armed_cue(&self, taps: u8) {
        // Two to four is what the setting offers; clamped rather than trusted,
        // because a cue is not the place to discover a bad value and a silent
        // or endless one would be the result.
        let taps = taps.clamp(2, 4);
        let mut segments: Vec<(f32, u32)> = Vec::with_capacity(taps as usize * 2);
        for i in 0..taps {
            segments.push((660.0, 120));
            // No trailing gap: the pattern should end on the sound, so its end
            // is where the rider hears it rather than 250 ms later.
            if i + 1 < taps {
                segments.push((0.0, 250));
            }
        }
        let pcm = render_segments(&segments, AudioCue::CaptureWaiting.amplitude());
        let mut q = self.cue_queue.lock();
        if !q.is_empty()
            && AudioCue::CaptureWaiting.priority() < self.cue_priority.load(Ordering::Relaxed)
        {
            return;
        }
        q.clear();
        q.extend(pcm);
        self.cue_priority
            .store(AudioCue::CaptureWaiting.priority(), Ordering::Relaxed);
    }

    /// Hands the output a stretch of a recording being previewed.
    ///
    /// The transport lives on the Dart side, which is the point: previewing a
    /// file means reading it, and reading it must not happen anywhere near the
    /// audio thread. What crosses is decoded samples and nothing else, so this
    /// end is a queue and a cap.
    ///
    /// Returns what it accepted. A caller that keeps pushing past the cap is
    /// running ahead of the speaker rather than feeding it, and needs to be
    /// told so rather than have its audio silently dropped — the position
    /// readout is derived from what went in against what is left.
    pub fn preview_push(&self, samples: &[f32]) -> usize {
        let mut q = self.preview_queue.lock();
        let room = MAX_QUEUED_OUTPUT_SAMPLES.saturating_sub(q.len());
        let take = room.min(samples.len());
        q.extend(samples[..take].iter().copied());
        take
    }

    /// How much is still waiting to be heard. Position is what was pushed
    /// minus this, which is the only honest way to say where the playhead is:
    /// the queue drains at the speaker's rate, not at a timer's.
    pub fn preview_queued(&self) -> usize {
        // Including what the preview chain still has, which is why this is not
        // simply the queue's length. With the chain on, its work is part of
        // the distance between the transport and the ear, and a transport that
        // could not see it would read an empty queue and push the whole file.
        self.preview_queue.lock().len() + self.preview_inflight.load(Ordering::Acquire)
    }

    /// The same, but through the capture chain first.
    ///
    /// Cheap here: the samples go to a thread that owns the chain, and this
    /// returns as soon as they are handed over. The first call starts that
    /// thread, which then spends seconds loading a model on a low-end phone —
    /// during which this keeps accepting and [`Self::preview_queued`] keeps
    /// reporting them as outstanding, so the transport waits instead of
    /// reading an empty queue and pushing the whole file at it.
    ///
    /// Returns what it accepted of the *input*. Up to one block of that stays
    /// inside the chain waiting for the rest of itself, so the playhead can
    /// read at most 10 ms ahead of the ear — bounded, and it comes back on the
    /// next call.
    pub fn preview_push_processed(self: &Arc<Self>, samples: &[f32]) -> usize {
        let mut guard = self.preview_tx.lock();
        if guard.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<Vec<f32>>();
            let shared = Arc::clone(self);
            let generation = self.preview_generation.load(Ordering::Acquire);
            match std::thread::Builder::new()
                .name("mw-preview".into())
                .spawn(move || preview_worker(shared, rx, generation))
            {
                Ok(_) => *guard = Some(tx),
                Err(e) => {
                    // Nothing to be done about it, and silence with a reason
                    // in the log beats a transport that spins for ever
                    // pushing at a thread that does not exist.
                    tracing::warn!("could not start the preview chain: {e}");
                    return 0;
                }
            }
        }
        let Some(tx) = guard.as_ref() else {
            return 0;
        };
        self.preview_inflight
            .fetch_add(samples.len(), Ordering::AcqRel);
        if tx.send(samples.to_vec()).is_err() {
            self.preview_inflight
                .fetch_sub(samples.len(), Ordering::AcqRel);
            *guard = None;
            return 0;
        }
        samples.len()
    }

    /// Throws the preview chain away, so the next listen starts clean.
    ///
    /// Every stage in it adapts — the noise floor, the AGC, the enhancer's
    /// recurrent state — and a seek is a jump to unrelated audio. Carrying the
    /// adaptation across one would apply a floor learned from a motorway to a
    /// stretch of speech in a room.
    pub fn preview_reset_chain(&self) {
        // The generation moves first. A worker part way through a block is
        // holding audio for where the listener *was*, and pushing it after the
        // seek would play a moment they have just decided not to hear.
        self.preview_generation.fetch_add(1, Ordering::AcqRel);
        *self.preview_tx.lock() = None;
        self.preview_inflight.store(0, Ordering::Release);
    }

    /// Stop, and seek — both are this, since seeking is throwing away what was
    /// queued for somewhere else and refilling from the new position.
    pub fn preview_clear(&self) {
        self.preview_queue.lock().clear();
    }

    /// Queues a steady test tone of the given length.
    pub fn play_test_tone(&self, millis: u32) {
        let pcm = render_segments(&[(440.0, millis)], 0.22);
        let mut q = self.cue_queue.lock();
        q.clear();
        q.extend(pcm);
        // Takes `Test`'s priority rather than leaving whatever the last cue
        // set. A rider pressed a button and is waiting to hear this, so it
        // should not be cut off — and, the other way round, a high priority
        // left over from an earlier cue must not silence ordinary ones for as
        // long as the tone runs.
        self.cue_priority
            .store(AudioCue::Test.priority(), Ordering::Relaxed);
    }

    pub fn stop_test_tone(&self) {
        self.cue_queue.lock().clear();
    }

    pub fn test_tone_active(&self) -> bool {
        !self.cue_queue.lock().is_empty()
    }

    /// Playback level in dBFS.
    pub fn output_level_db(&self) -> f32 {
        self.output_level.load(Ordering::Relaxed) as f32 / 100.0 - 120.0
    }

    /// Requests different capture/playback devices. `None` selects the system
    /// default. Takes effect within a few hundred milliseconds.
    pub fn set_devices(&self, input: Option<String>, output: Option<String>) {
        *self.device_request.lock() = (input, output);
        // Bumped with the wake lock held so the watcher cannot be part-way
        // through deciding to sleep: see [`Self::await_device_change`].
        let _guard = self.device_wake.lock();
        self.device_generation.fetch_add(1, Ordering::Release);
        self.device_changed.notify_all();
    }

    pub fn devices(&self) -> (Option<String>, Option<String>) {
        self.device_request.lock().clone()
    }

    fn device_generation(&self) -> u64 {
        self.device_generation.load(Ordering::Acquire)
    }

    /// Keys or unkeys the microphone, with the radio-style confirmation cue.
    ///
    /// The cue lives here rather than in the UI so every route into
    /// transmitting sounds the same: the on-screen button, the floating
    /// overlay and a Bluetooth handlebar remote. It only fires on an actual
    /// change, so a remote that repeats while held stays quiet.
    ///
    /// This plays into the *playback* queue, so it is heard locally and never
    /// reaches the far end.
    pub fn set_transmitting(&self, on: bool) {
        let previous = self.transmitting.swap(on, Ordering::Relaxed);
        if previous != on {
            self.play_cue(if on {
                AudioCue::TransmitStart
            } else {
                AudioCue::TransmitEnd
            });
        }
    }

    pub fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
    }

    pub fn set_deafened(&self, on: bool) {
        self.deafened.store(on, Ordering::Relaxed);
        if on {
            self.playback_queue.lock().clear();
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn is_deafened(&self) -> bool {
        self.deafened.load(Ordering::Relaxed)
    }

    /// Current input level in dBFS.
    pub fn input_level_db(&self) -> f32 {
        self.input_level.load(Ordering::Relaxed) as f32 / 100.0 - 120.0
    }

    pub fn speech_detected(&self) -> bool {
        self.speech_detected.load(Ordering::Relaxed)
    }

    fn store_level(&self, db: f32) {
        let v = ((db + 120.0).clamp(0.0, 120.0) * 100.0) as u32;
        self.input_level.store(v, Ordering::Relaxed);
    }

    fn store_output_level(&self, db: f32) {
        let v = ((db + 120.0).clamp(0.0, 120.0) * 100.0) as u32;
        self.output_level.store(v, Ordering::Relaxed);
    }

    fn store_threshold(&self, db: f32) {
        let v = ((db + 120.0).clamp(0.0, 120.0) * 100.0) as u32;
        self.activation_threshold.store(v, Ordering::Relaxed);
    }

    /// Level voice activation currently opens at, in dBFS.
    pub fn activation_threshold_db(&self) -> f32 {
        self.activation_threshold.load(Ordering::Relaxed) as f32 / 100.0 - 120.0
    }

    fn store_noise_floor(&self, db: f32) {
        let v = ((db + 120.0).clamp(0.0, 120.0) * 100.0) as u32;
        self.noise_floor.store(v, Ordering::Relaxed);
    }

    /// Tracked background noise level in dBFS.
    ///
    /// Reported separately from the activation threshold because the gap
    /// between the two is the margin the rider is actually tuning: on a
    /// motorcycle the floor moves with speed, and seeing only the threshold
    /// makes a rising floor look like a mis-set control.
    pub fn noise_floor_db(&self) -> f32 {
        self.noise_floor.load(Ordering::Relaxed) as f32 / 100.0 - 120.0
    }

    /// Queues a received voice packet for decoding and playback.
    ///
    /// `slot` identifies which server the packet came from, so that concurrent
    /// sessions cannot collide on session id.
    pub fn push_incoming(&self, slot: u16, packet: &VoicePacket) {
        let epoch = self.interruption_playout_epoch.load(Ordering::Acquire);
        if self.deafened.load(Ordering::Relaxed) || epoch & 1 != 0 {
            return;
        }
        let Some(session) = packet.session else {
            return;
        };
        let key = stream_key(slot, session);
        let mut speakers = self.speakers.lock();
        if self.interruption_playout_epoch.load(Ordering::Acquire) != epoch {
            return;
        }
        let buf = match speakers.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match SpeakerBuffer::new() {
                Ok(b) => e.insert(b),
                Err(_) => return,
            },
        };
        buf.push(packet.sequence, packet.opus.clone(), packet.terminator);
        drop(speakers);
        // Somebody started talking. Nothing else would wake the mixer for the
        // first packet of a burst: the output callback only asks for more when
        // it is already draining something.
        self.signal_work();
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
        // Tear down any active preview worker immediately rather than waiting
        // for its idle timeout, breaking the `Arc<AudioShared>` reference cycle.
        self.preview_reset_chain();
        // Both threads are asleep on a condvar by design, so setting the flag
        // alone leaves them there until their timeout expires. Waking them is
        // what makes shutdown prompt rather than eventual.
        self.signal_work();
        let _guard = self.device_wake.lock();
        self.device_changed.notify_all();
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// Tells the DSP worker there is something waiting for it.
    ///
    /// Called from the cpal callbacks, which are real-time threads: this takes
    /// an uncontended lock and sets a bool, which is the same order of cost as
    /// the queue lock they already hold on either side of it.
    fn signal_work(&self) {
        *self.work_pending.lock() = true;
        self.work_ready.notify_one();
    }

    /// Blocks the worker until there is work, or `timeout` elapses.
    ///
    /// The timeout is a backstop, not the mechanism. Everything that produces
    /// work signals, so under normal running this returns because it was woken;
    /// the deadline only decides how long a missed signal could ever cost, and
    /// keeps [`Self::is_running`] being re-read on an idle engine.
    fn await_work(&self, timeout: Duration) {
        let mut pending = self.work_pending.lock();
        if !*pending {
            self.work_ready.wait_for(&mut pending, timeout);
        }
        *pending = false;
    }

    pub fn audio_wanted(&self) -> bool {
        self.audio_wanted.load(Ordering::Acquire)
    }

    /// Whether the input half of the pair should be opened at all.
    ///
    /// **Defaults to true, so nothing changes for a caller that never asks.**
    /// `false` is the listening state of `docs/CAPTURE_ON_DEMAND.md`: output
    /// alive so the group and whatever music is playing are audible at full
    /// bandwidth, and no capture stream, which is what lets a Bluetooth headset
    /// fall back off the hands-free profile.
    ///
    /// **The chain is deliberately not told.** From its side there is simply
    /// nothing arriving, and every transmission mode then produces nothing
    /// without a single special case: `Continuous` still computes an open gate
    /// and encodes no blocks because no blocks come. Starvation does the work a
    /// mode matrix would otherwise have to.
    ///
    /// Not a mute and not silence. Feeding zeros instead would trip the capture
    /// worker's bit-exact-zero watchdog on every listening stretch — it counts
    /// zero blocks that were *delivered*, and no delivery is not a delivery of
    /// zeros.
    pub fn capture_wanted(&self) -> bool {
        self.capture_wanted.load(Ordering::Acquire)
    }

    /// Turns the gesture on or off.
    ///
    /// The length is no longer a parameter: it is always three taps, inside
    /// three seconds. See `gesture::TAPS_WANTED`.
    pub fn set_tap_detection(&self, enabled: bool) {
        // **Settles from the moment it is switched on.** Arming it is one of
        // the two moments artefacts arrive — the other is a stream being
        // built, below — and in pocket mode a false gesture does not merely
        // mis-count: it takes the rider's claim on the microphone, opens
        // capture and starts the silence counting. See `SETTLE_MS`.
        if enabled && !self.tap_enabled.swap(true, Ordering::Release) {
            self.tap_phone.lock().begin_settling();
        } else {
            self.tap_enabled.store(enabled, Ordering::Release);
        }
    }

    pub fn tap_detection_enabled(&self) -> bool {
        self.tap_enabled.load(Ordering::Acquire)
    }

    fn tap_input_wanted(&self) -> bool {
        self.tap_detection_enabled() && !self.capture_wanted()
    }

    /// What the tap detector is seeing.
    pub fn tap_stats(&self) -> crate::audio::tap_stats::AcousticStats {
        self.tap_phone.lock().stats()
    }

    /// Whether the live microphone is the phone's own.
    ///
    /// **The only microphone taps are listened for on.** A detector ran on the
    /// helmet's for four builds and never worked: a hands-free link's own AGC
    /// and codec smear a transient, which is the only thing that distinguishes
    /// a strike from a sound. The way out of capture is a silence now, not a
    /// tap — see `AppState`'s capture idle.
    ///
    /// Routes 0 and 1; see `record::Recorded` for the numbers, which are a
    /// wire format shared with every recording already on a rider's phone.
    /// **Route 0 means not reported**, and counts as the phone: iOS's
    /// listening session asks for the built-in input explicitly, so an
    /// unreported route there is the phone's own, and failing towards
    /// detection beats failing towards a rider who cannot stop talking.
    pub fn phone_mic(&self) -> bool {
        matches!(self.route(), 0 | 1)
    }

    /// How many gestures have completed since the engine started.
    ///
    /// A count rather than a flag, so a poller that misses a tick still sees
    /// both of two gestures rather than one — the same reason the recorder
    /// counts dropped blocks instead of setting a boolean.
    pub fn tap_gesture_count(&self) -> u64 {
        self.tap_gestures.load(Ordering::Acquire)
    }

    /// Opens or closes the input half, rebuilding the streams to do it.
    ///
    /// A rebuild rather than a pause, because the two profiles do not agree
    /// about the sample rate: nothing in this project asks the platform for one
    /// — `default_output_config` is taken as-is and a [`Resampler`] absorbs the
    /// difference — and hands-free reports 8 or 16 kHz where A2DP reports 44.1
    /// or 48. A profile change therefore invalidates *both* stream
    /// configurations, so both are rebuilt, which is what the device thread
    /// already does for every other reason.
    /// Returns whether a rebuild was actually started, so a caller knows
    /// whether there is anything to wait on. [`Self::await_open`] blocks until
    /// an outcome is published, and publishing one is the device thread's job —
    /// so waiting when nothing was asked for is a ten-second stall, and reading
    /// the *previous* open's verdict is the subtler version of the same bug.
    #[must_use]
    pub fn set_capture_wanted(&self, wanted: bool) -> bool {
        // **A flag the worker writes is stale while the worker does not
        // run**, which used to be cleared here: the tap detector read a
        // speech flag written by the chain, the chain is not fed while
        // listening, and a rider who was talking when capture stopped left it
        // reading true for ever — the detector deaf on every block, reported
        // as tap recognition on the phone becoming "very bad". The helmet
        // detector that needed the flag is gone and so is the flag; the shape
        // of the bug is worth keeping in mind for the next one.
        if self.capture_wanted.swap(wanted, Ordering::AcqRel) == wanted {
            return false;
        }
        // Nothing to rebuild until the devices are wanted at all; the next open
        // reads the flag.
        if !self.audio_wanted() || self.platform_interrupted() {
            return false;
        }
        // Cleared before the request rather than after the answer, for the
        // reason `set_audio_wanted` gives: otherwise the caller can be handed
        // the verdict on the open before this one.
        *self.open_outcome.lock() = None;
        let _guard = self.device_wake.lock();
        self.device_generation.fetch_add(1, Ordering::Release);
        self.device_changed.notify_all();
        true
    }

    /// Asks for the devices to be opened or closed.
    ///
    /// Returns at once; the work happens on the device thread, which owns the
    /// streams because cpal's are not `Send` everywhere. Wait on
    /// [`Self::await_open`] for the answer when turning them on.
    ///
    /// Rides on the device generation rather than introducing a second thing
    /// to watch: from the thread's side "which devices" and "any devices at
    /// all" are the same question, asked whenever that counter moves.
    pub fn set_audio_wanted(&self, wanted: bool) {
        let previous = self.audio_wanted.swap(wanted, Ordering::AcqRel);

        // A deliberate open or close is not a recovery, whatever a stream said
        // on its way down. Left set, a straggling error from the last close
        // would put the second-long recovery pause in front of the next call's
        // microphone — a rider pressing talk and losing the start of a sentence
        // to a wait that exists to protect a driver from being hammered.
        self.reopen_pending.store(false, Ordering::Release);

        if wanted {
            // Asking again after a refusal is a retry; asking again after a
            // success is a no-op. Treating both as "no change" would mean a
            // rider whose headset was claimed by another app the first time
            // could never get the microphone back without restarting.
            let already_open = previous && matches!(*self.open_outcome.lock(), Some(Ok(())));
            if already_open {
                return;
            }
            // Cleared before the request, not after the answer: otherwise the
            // caller can be handed the verdict on the *previous* open.
            *self.open_outcome.lock() = None;
        } else if !previous {
            return;
        }

        let _guard = self.device_wake.lock();
        self.device_generation.fetch_add(1, Ordering::Release);
        self.device_changed.notify_all();
    }

    /// Asks for the streams to be rebuilt because one of them has died.
    ///
    /// cpal reports a stream that has been taken away — a headset unplugged, a
    /// route changed under us, another app claiming the device — through the
    /// error callback and then goes quiet forever. Nothing polls the stream
    /// afterwards, so without this the microphone simply stops: the meter sits
    /// at silence, the far end hears nothing, and the app has no idea anything
    /// is wrong. Android is where it bites, because moving between the floating
    /// window and the activity is enough to change the routing.
    ///
    /// Called from cpal's error thread, never from a data callback, and only
    /// when the stream is already gone — so the lock taken here cannot delay
    /// audio that is still flowing.
    pub fn request_reopen(&self) {
        // A stream that errors on the way down, after the devices were given
        // back on purpose, is not a fault to recover from.
        if !self.audio_wanted() || self.platform_interrupted() {
            return;
        }
        let _guard = self.device_wake.lock();
        if !self.audio_wanted() || self.platform_interrupted() {
            return;
        }
        if self.reopen_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        self.device_generation.fetch_add(1, Ordering::Release);
        self.device_changed.notify_all();
    }

    fn platform_interrupted(&self) -> bool {
        self.platform_interrupted.load(Ordering::Acquire)
    }

    /// Suspends hardware recovery while Siri or a phone call owns iOS audio.
    /// An ending interruption wakes the worker only to reconcile current
    /// intent, not the capture request that was active when it started.
    pub fn set_platform_audio_interrupted(&self, interrupted: bool) {
        let _guard = self.device_wake.lock();
        if self
            .platform_interrupted
            .swap(interrupted, Ordering::AcqRel)
            == interrupted
        {
            return;
        }
        if interrupted {
            let epoch = self.interruption_playout_epoch.load(Ordering::Relaxed);
            if epoch & 1 == 0 {
                self.interruption_playout_epoch
                    .fetch_add(1, Ordering::Release);
            }
            // Both the jitter buffers and already mixed PCM are now stale.
            // Do not feed either from the wire until playback actually opens.
            self.discard_in_flight();
            self.reverb.lock().reset();
        }
        self.reopen_pending
            .store(!interrupted && self.audio_wanted(), Ordering::Release);
        self.device_generation.fetch_add(1, Ordering::Release);
        self.device_changed.notify_all();
    }

    fn finish_interrupted_playout(&self, generation: u64) {
        // Most successful opens are not coming back from an interruption.
        if self.interruption_playout_epoch.load(Ordering::Relaxed) & 1 == 0 {
            return;
        }
        let _guard = self.device_wake.lock();
        if self.audio_wanted()
            && !self.platform_interrupted()
            && self.device_generation() == generation
            && self.interruption_playout_epoch.load(Ordering::Relaxed) & 1 != 0
        {
            self.interruption_playout_epoch
                .fetch_add(1, Ordering::Release);
            tracing::info!("interruption playback resumed with fresh audio");
        }
    }

    /// Whether this pass of the device thread is a recovery, clearing the flag.
    fn take_reopen_request(&self) -> bool {
        self.reopen_pending.swap(false, Ordering::AcqRel)
    }

    /// Waits for the pending open to succeed or fail.
    ///
    /// Timing out is reported as a failure rather than as success, because the
    /// caller is about to join a conversation and "the microphone did not open
    /// in ten seconds" is the same news to a rider as "it did not open".
    pub fn await_open(&self, timeout: Duration) -> std::result::Result<(), String> {
        let mut outcome = self.open_outcome.lock();
        if outcome.is_none() {
            self.open_settled.wait_for(&mut outcome, timeout);
        }
        match outcome.clone() {
            Some(result) => result,
            None => Err("the audio device did not open in time".into()),
        }
    }

    fn publish_open(&self, result: std::result::Result<(), String>) {
        *self.open_outcome.lock() = Some(result);
        self.open_settled.notify_all();
    }

    /// Throws away everything in flight when the devices close.
    ///
    /// Without this the queues keep whatever was captured at the moment of
    /// closing, and the next call opens with a fragment of the last one still
    /// in them — heard as a bark of stale audio at the far end. The meters are
    /// reset for the same reason: a bar frozen at the last level anybody spoke
    /// at reads as a live microphone.
    fn discard_in_flight(&self) {
        self.capture_queue.lock().clear();
        self.playback_queue.lock().clear();
        self.monitor_queue.lock().clear();
        self.echo_reference.lock().clear();
        self.speakers.lock().clear();
        // Clearing the speakers resets their frame counters to nothing, so a
        // mark taken against the old ones would make the next window's counts
        // go backwards and read as a link that had suddenly become perfect.
        *self.loss_mark.lock() = (0, 0);
        self.inbound_loss_pct.store(0, Ordering::Relaxed);
        self.active_speakers.store(0, Ordering::Relaxed);
        self.playing_speakers.store(0, Ordering::Relaxed);
        self.speech_detected.store(false, Ordering::Relaxed);
        self.store_level(SILENT_DB);
        self.store_output_level(SILENT_DB);
        self.store_threshold(SILENT_DB);
        self.store_noise_floor(SILENT_DB);
    }

    /// Blocks the device watcher until the requested devices change.
    ///
    /// `seen` is the generation the caller has already acted on. Re-reading it
    /// under the lock is what makes this race-free: a [`Self::set_devices`]
    /// arriving now is either already visible here, or is still waiting for the
    /// lock this releases on the way into the wait.
    fn await_device_change(&self, seen: u64, timeout: Duration) {
        let mut guard = self.device_wake.lock();
        if self.device_generation() != seen || !self.is_running() {
            return;
        }
        self.device_changed.wait_for(&mut guard, timeout);
    }
}

/// Combines a server slot and a session id into a globally unique speaker key.
#[inline]
pub fn stream_key(slot: u16, session: u32) -> u64 {
    ((slot as u64) << 32) | session as u64
}

/// Mixes one frame from every active speaker into the playback queue.
///
/// Split out so it can be tested without any audio hardware.
pub fn mix_speakers(shared: &AudioShared, scratch: &mut Vec<f32>, mixed: &mut Vec<f32>) {
    mixed.clear();
    let epoch = shared.interruption_playout_epoch.load(Ordering::Acquire);
    if epoch & 1 != 0 {
        return;
    }
    if scratch.len() != FRAME_SAMPLES {
        scratch.resize(FRAME_SAMPLES, 0.0);
    }

    let mut speakers = shared.speakers.lock();
    if shared.interruption_playout_epoch.load(Ordering::Acquire) != epoch {
        return;
    }
    let mut active = 0usize;

    let normalise = shared.normalise_levels_enabled();
    let base_target = shared.jitter_target_frames.load(Ordering::Relaxed);
    speakers.retain(|_, buf| {
        if buf.is_finished() {
            return false;
        }
        buf.set_normalisation(normalise);
        buf.set_base_target(base_target);
        if !buf.ready() {
            // Held but not played: a burst shorter than the target backlog
            // would otherwise wait for a transmission that already finished.
            buf.note_waiting();
            return true;
        }
        // Mix only what `pop_samples` returned. Mixing the whole scratch slice
        // regardless would append whatever the previous speaker left in its
        // tail whenever a stream ends mid-frame, heard as a hiss underneath.
        let n = buf.pop_samples(scratch);
        if n > 0 {
            if mixed.len() < n {
                mixed.resize(n, 0.0);
            }
            for (m, s) in mixed.iter_mut().zip(scratch[..n].iter()) {
                *m += *s;
            }
            active += 1;
        }
        true
    });

    // Anyone still holding frames is audio we owe the listener, whether or not
    // it was played this round. Counting only what was played would leave the
    // underrun meter blind to a buffer that is holding back — which is exactly
    // the failure worth catching.
    let expecting = speakers.values().filter(|b| b.buffered() > 0).count();
    // Separately: how many are actually mid-stream, as against still filling.
    //
    // This is what the dropout counter is gated on, and the distinction is the
    // whole of it. A buffer that is filling produces no audio on purpose — for
    // the length of its target backlog, at the start of every utterance — and
    // counting that as a gap made the meter grow *faster* the deeper the
    // buffer was set, which is precisely backwards from what it is read for.
    let playing = speakers.values().filter(|b| b.is_playing()).count();
    let (invented, decoded) = speakers
        .values()
        .map(|b| b.frame_counts())
        .fold((0u64, 0u64), |(a, c), (x, y)| (a + x, c + y));
    shared.concealed_frames.store(invented, Ordering::Relaxed);
    shared.decoded_frames.store(decoded, Ordering::Relaxed);
    shared.note_inbound_loss(invented, decoded);
    drop(speakers);

    shared
        .active_speakers
        .store(active.max(expecting) as u32, Ordering::Relaxed);
    shared
        .playing_speakers
        .store(playing as u32, Ordering::Relaxed);
    if active == 0 {
        mixed.clear();
        return;
    }
    // Soft-limit the sum so several simultaneous speakers cannot clip.
    if active > 1 {
        let scale = 1.0 / (active as f32).sqrt();
        for s in mixed.iter_mut() {
            *s *= scale;
        }
    }
    for s in mixed.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }

    // Applied to the mixed voices and nothing else: cues and the loopback
    // monitor join further downstream, and neither wants a room around it.
    if shared.reverb_enabled() {
        let mut reverb = shared.reverb.lock();
        if shared.interruption_playout_epoch.load(Ordering::Acquire) != epoch {
            mixed.clear();
            return;
        }
        reverb.process(mixed);
    }

    let mut q = shared.playback_queue.lock();
    if shared.interruption_playout_epoch.load(Ordering::Acquire) != epoch {
        mixed.clear();
    } else if q.len() + mixed.len() <= MAX_QUEUED_OUTPUT_SAMPLES {
        q.extend(mixed.iter().copied());
    }
}

/// Configuration for the engine.
#[derive(Debug, Clone)]
pub struct AudioConfig {
    pub noise_profile: NoiseProfile,
    pub quality: Quality,
    pub transmit_mode: TransmitMode,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            noise_profile: NoiseProfile::Standard,
            quality: Quality::Balanced,
            transmit_mode: TransmitMode::VoiceActivity,
            input_device: None,
            output_device: None,
        }
    }
}

/// Collects up to `want` samples of what should be played, and records the
/// echo reference for the capture chain.
///
/// The ordering is the whole point, so it lives here rather than inline in the
/// output callback where it cannot be tested. Remote audio becomes the echo
/// reference; monitoring is mixed in afterwards and never referenced.
///
/// Referencing the monitor would hand the canceller the near-end talker as its
/// far-end signal, and an adaptive filter told that the person at the
/// microphone is the echo will duly learn to remove them — heard as one's own
/// voice disappearing under a howl, which is the opposite of a microphone test.
fn fill_output_block(shared: &AudioShared, want: usize, out: &mut Vec<f32>) -> usize {
    out.clear();
    {
        let mut queue = shared.playback_queue.lock();
        for _ in 0..want {
            match queue.pop_front() {
                Some(s) => out.push(s),
                None => break,
            }
        }
    }

    // Cues are mixed over the voice, never queued behind it.
    //
    // Appending them instead makes a cue *displace* speech rather than sound
    // over it: every cue pushes the voice already queued further into the
    // future, so latency grows by the length of each one and never comes back,
    // until the queue hits its cap and starts discarding audio. A cue that
    // repeats — the dialing one does, every few seconds — turns that into a
    // steady climb, heard as speech breaking up for reasons that have nothing
    // to do with the network.
    mix_in(&shared.cue_queue, want, out);

    // Beside the cues and before the echo reference is taken: a preview really
    // does come out of the speaker, so the canceller has to know about it or
    // playing a recording back through a helmet would train the canceller on a
    // signal it never sees again.
    mix_in(&shared.preview_queue, want, out);

    // Taken after the cues, because they genuinely come out of the speaker and
    // genuinely echo back into the microphone, and at 48 kHz before resampling
    // so it matches what the capture chain sees.
    //
    // Returns how much went in, because **the caller has to keep this stream in
    // step with real time** and cannot do that without knowing. See
    // [`record_played_silence`].
    let recorded = out.len();
    {
        let mut echo = shared.echo_reference.lock();
        // Trimmed from the front rather than cleared.
        //
        // Clearing threw away the *recent* samples along with the stale ones,
        // and the recent ones are precisely what the worker is about to ask
        // for — so a single stall cost the canceller its whole reference and
        // forced it to find the path again. Dropping the oldest keeps the
        // newest, which is the half worth keeping.
        let over = (echo.len() + out.len()).saturating_sub(MAX_QUEUED_OUTPUT_SAMPLES);
        if over > 0 {
            let drop = over.min(echo.len());
            echo.drain(..drop);
        }
        echo.extend(out.iter().copied());
    }

    // Monitoring is mixed in last, after the reference has been taken, so the
    // canceller never sees the near-end talker as its own far-end signal.
    mix_in(&shared.monitor_queue, want, out);
    recorded
}

/// Records that the speaker played `samples` of silence that no mixer produced.
///
/// # Why silence has to be written down
///
/// [`fill_output_block`] only records what it had to play. When nobody is
/// talking it pulls nothing, records nothing, and the output callback fills the
/// device with zeros — real silence, genuinely out of the speaker, and absent
/// from the reference. So the reference was not a recording of the speaker at
/// all: it was a recording of the speaker *with every pause cut out*, and the
/// offset between a reference sample and the moment it was heard moved at every
/// gap in the far end's speech.
///
/// Measured on build 123: **44% of blocks handed the canceller an empty
/// reference** while the far end was talking, which the decision log could not
/// distinguish from a far end that was quiet until `echo_ref_samples` existed.
///
/// It is not what broke that recording — the loud blocks did have a reference,
/// and the fault was a filter far shorter than the room. It is a precondition
/// for anything better: AEC3 and every port of it expect exactly one 10 ms
/// render frame per 10 ms capture frame, in step with the clock, for ever.
fn record_played_silence(shared: &AudioShared, samples: usize) {
    if samples == 0 {
        return;
    }
    let mut echo = shared.echo_reference.lock();
    let over = (echo.len() + samples).saturating_sub(MAX_QUEUED_OUTPUT_SAMPLES);
    if over > 0 {
        let drop = over.min(echo.len());
        echo.drain(..drop);
    }
    echo.extend(std::iter::repeat_n(0.0, samples));
}

/// Mixes up to `want` samples from `queue` over `out`, extending it when the
/// queue outruns it — a cue or the monitor has to be able to drive the output
/// on its own when nothing else is playing.
fn mix_in(queue: &Mutex<VecDeque<f32>>, want: usize, out: &mut Vec<f32>) {
    let mut queue = queue.lock();
    for i in 0..want {
        let Some(sample) = queue.pop_front() else {
            break;
        };
        match out.get_mut(i) {
            Some(existing) => *existing = (*existing + sample).clamp(-1.0, 1.0),
            None => out.push(sample.clamp(-1.0, 1.0)),
        }
    }
}

/// Lists the available input and output device names.
pub fn list_devices() -> (Vec<String>, Vec<String>) {
    let host = cpal::default_host();
    // cpal 0.18 exposes the device name through `Display` rather than a `name()`
    // method; `description()` carries the richer structured metadata.
    let inputs = host
        .input_devices()
        .map(|it| it.map(|d| d.to_string()).collect())
        .unwrap_or_default();
    let outputs = host
        .output_devices()
        .map(|it| it.map(|d| d.to_string()).collect())
        .unwrap_or_default();
    (inputs, outputs)
}

fn pick_input(host: &cpal::Host, name: Option<&str>) -> Option<cpal::Device> {
    if let Some(n) = name {
        if let Ok(mut it) = host.input_devices() {
            if let Some(d) = it.find(|d| d.to_string() == n) {
                return Some(d);
            }
        }
    }
    host.default_input_device()
}

fn pick_output(host: &cpal::Host, name: Option<&str>) -> Option<cpal::Device> {
    if let Some(n) = name {
        if let Ok(mut it) = host.output_devices() {
            if let Some(d) = it.find(|d| d.to_string() == n) {
                return Some(d);
            }
        }
    }
    host.default_output_device()
}

/// Handle to a running engine. Dropping it stops audio.
pub struct AudioEngine {
    shared: Arc<AudioShared>,
    /// Signals the device thread to tear down its streams.
    _thread: std::thread::JoinHandle<()>,
}

impl AudioEngine {
    pub fn shared(&self) -> Arc<AudioShared> {
        self.shared.clone()
    }

    /// Starts capture and playback.
    ///
    /// `on_frame` is called from the worker thread for every encoded 20 ms frame
    /// that should be transmitted.
    pub fn start<F>(config: AudioConfig, mut on_frame: F) -> Result<Self>
    where
        F: FnMut(u64, Vec<u8>, bool) + Send + 'static,
    {
        let shared = Arc::new(AudioShared::new());
        // Seeded from the starting configuration, since these now live here
        // rather than being read out of the config by the capture loop.
        shared.set_transmit_mode(config.transmit_mode);
        shared.set_noise_profile(config.noise_profile);
        shared.set_quality(config.quality);
        // Seed the request with the starting choice so `devices()` reports it.
        *shared.device_request.lock() = (config.input_device.clone(), config.output_device.clone());

        // cpal streams are not Send on every platform, so they are created and
        // owned by a dedicated thread that outlives them.
        //
        // Nothing is opened here. The thread starts with the devices shut and
        // waits to be asked, which is what makes the microphone a thing this
        // app holds during a conversation rather than for as long as it is
        // installed. See [`AudioShared::set_audio_wanted`].
        let dev_shared = shared.clone();
        let dev_config = config.clone();

        let thread = std::thread::Builder::new()
            .name("mumbleway-audio".into())
            .spawn(move || {
                let mut config = dev_config;
                let mut streams: Option<Streams> = None;
                // Deliberately not the current generation: the first pass has
                // to run so that a request arriving before the thread was
                // scheduled is not slept through.
                let mut applied = u64::MAX;
                let mut opened_at: Option<Instant> = None;
                let mut last_ticks = 0u64;
                let mut failed_reopen: Option<FailedReopen> = None;

                while dev_shared.is_running() {
                    let generation = dev_shared.device_generation();
                    if dev_shared.platform_interrupted() {
                        if streams.take().is_some() {
                            tracing::info!("audio streams suspended for platform interruption");
                        }
                        if generation != applied && !dev_shared.audio_wanted() {
                            dev_shared.discard_in_flight();
                        }
                        opened_at = None;
                        last_ticks = 0;
                        failed_reopen = None;
                        applied = generation;
                        dev_shared.await_device_change(applied, IDLE_WAKE);
                        continue;
                    }
                    let retry_delay = failed_reopen.and_then(|retry| {
                        retry.delay(
                            generation,
                            dev_shared.audio_wanted(),
                            dev_shared.tap_input_wanted(),
                            Instant::now(),
                        )
                    });
                    if retry_delay.is_none() {
                        failed_reopen = None;
                    }
                    let retry_due = retry_delay == Some(Duration::ZERO);
                    let pair_retry_due =
                        retry_due && failed_reopen.is_some_and(|r| r.target == ReopenTarget::Pair);
                    if generation != applied || pair_retry_due {
                        applied = generation;

                        // A rebuild asked for by a dying stream can be asked
                        // for again the instant the new one opens, if whatever
                        // killed the first is still there. Once a second is
                        // quick enough for a headset being swapped mid-ride and
                        // slow enough that a device which refuses to stay open
                        // cannot spin this thread — or, worse, hammer a driver
                        // that is already in trouble. Only recoveries wait; a
                        // rider changing the device in a dropdown is answered
                        // immediately, which is the case anyone is watching.
                        let reopening = pair_retry_due || dev_shared.take_reopen_request();
                        if reopening && !pair_retry_due {
                            if let Some(at) = opened_at {
                                if let Some(left) = REOPEN_INTERVAL.checked_sub(at.elapsed()) {
                                    std::thread::sleep(left);
                                }
                            }
                        }

                        let (input, output) = dev_shared.devices();
                        config.input_device = input;
                        config.output_device = output;

                        // The reopen throttle can overlap an interruption.
                        // Re-read the platform owner before touching devices.
                        if dev_shared.platform_interrupted() {
                            continue;
                        }

                        // Always closed first, whether this is a shutdown or a
                        // change of device: some drivers, and most Bluetooth
                        // headsets, allow only one exclusive client.
                        streams = None;

                        if dev_shared.audio_wanted() {
                            if pair_retry_due {
                                tracing::info!("retrying audio reopen after route failure");
                            }
                            match build_streams(&config, &dev_shared) {
                                Ok(s) => {
                                    tracing::info!("audio streams open");
                                    // Playback may reopen before iOS gives the
                                    // phone mic back. Keep the output playing
                                    // and retry only the missing tap input.
                                    failed_reopen = if cfg!(target_os = "ios")
                                        && s.0.is_none()
                                        && dev_shared.tap_input_wanted()
                                    {
                                        FailedReopen::schedule(
                                            None,
                                            generation,
                                            ReopenTarget::TapInput,
                                            Instant::now(),
                                        )
                                    } else {
                                        None
                                    };
                                    streams = Some(s);
                                    opened_at = Some(Instant::now());
                                    dev_shared.finish_interrupted_playout(generation);
                                    dev_shared.publish_open(Ok(()));
                                }
                                Err(e) => {
                                    // Reported rather than fatal: the engine
                                    // stays up with no device, so the user can
                                    // choose another instead of restarting.
                                    tracing::error!("audio device refused to open: {e}");
                                    dev_shared.publish_open(Err(e.to_string()));
                                    // On iOS an interruption can end before
                                    // the HFP route has any input channels.
                                    // The failed reopen leaves *no* stream to
                                    // report the next change, and the capture
                                    // watchdog needs an existing stream.
                                    // Retry recovery only: a deliberate open
                                    // still reports its failure immediately.
                                    if cfg!(target_os = "ios") && reopening {
                                        failed_reopen = FailedReopen::schedule(
                                            failed_reopen,
                                            generation,
                                            ReopenTarget::Pair,
                                            Instant::now(),
                                        );
                                    }
                                }
                            }
                        } else {
                            tracing::info!("audio streams closed");
                            opened_at = None;
                            failed_reopen = None;
                            dev_shared.discard_in_flight();
                        }
                    } else if retry_due {
                        if !dev_shared.audio_wanted()
                            || !dev_shared.tap_input_wanted()
                            || dev_shared.platform_interrupted()
                            || dev_shared.device_generation() != generation
                        {
                            failed_reopen = None;
                        } else if let Some((input @ None, _output)) = streams.as_mut() {
                            // Do not change the AVAudioSession category or
                            // replace the output. iOS listening already asks
                            // for the phone's input and excludes hands-free.
                            // If a non-phone route is still reported, wait
                            // without trying to open it.
                            if dev_shared.phone_mic() {
                                match start_tap_input(&config, &dev_shared) {
                                    Ok(stream) => {
                                        *input = Some(stream);
                                        opened_at = Some(Instant::now());
                                        tracing::info!(
                                            "tap input restored without reopening playback"
                                        );
                                    }
                                    Err(e) => tracing::info!("tap input not ready: {e}"),
                                }
                            }
                            failed_reopen = if input.is_none() {
                                FailedReopen::schedule(
                                    failed_reopen,
                                    generation,
                                    ReopenTarget::TapInput,
                                    Instant::now(),
                                )
                            } else {
                                None
                            };
                        } else {
                            failed_reopen = None;
                        }
                    }

                    // Is the microphone still actually being read?
                    //
                    // The error callback is the polite way to be told a stream
                    // has gone, and it is not always used: on Android a
                    // capture stream taken away by a routing change can simply
                    // stop calling back, saying nothing. That leaves the app
                    // holding a stream object that will never produce another
                    // sample, a meter at silence, and a rider being heard by
                    // nobody with nothing anywhere to say why.
                    //
                    // So the callbacks themselves are the evidence. They come
                    // every few milliseconds whether or not anyone is
                    // speaking — silence is still samples — so a whole second
                    // without one means the stream is gone, not that the rider
                    // is quiet.
                    //
                    // Watch an existing input stream, including the phone's
                    // tap input while listening. An output-only reopen has
                    // no input callbacks to time; it is handled above.
                    let capturing = streams
                        .as_ref()
                        .map(|(input, _)| input.is_some())
                        .unwrap_or(false);
                    if capturing && dev_shared.audio_wanted() {
                        let ticks = dev_shared.capture_ticks.load(Ordering::Relaxed);
                        let settled = opened_at
                            .map(|at| at.elapsed() >= CAPTURE_WATCHDOG)
                            .unwrap_or(false);
                        if settled && ticks == last_ticks {
                            tracing::warn!("capture stream stopped delivering audio; rebuilding");
                            dev_shared.request_reopen();
                        }
                        last_ticks = ticks;
                    }

                    // Woken by `set_devices` and `set_audio_wanted`, not by a
                    // clock. This thread exists to notice a value that changes
                    // when the user taps a dropdown or joins a server, and it
                    // used to look ten times a second for the entire life of
                    // the app to catch it. The timeout is what paces the
                    // watchdog above; nothing else needs a tick — and with the
                    // devices shut there is nothing to watch, so it goes back
                    // to sleeping properly rather than waking every second for
                    // the life of an app that is not in a call.
                    let audio_wanted = dev_shared.audio_wanted();
                    let idle = if audio_wanted {
                        CAPTURE_WATCHDOG
                    } else {
                        IDLE_WAKE
                    };
                    let wait = failed_reopen
                        .and_then(|retry| {
                            retry.delay(
                                applied,
                                audio_wanted,
                                dev_shared.tap_input_wanted(),
                                Instant::now(),
                            )
                        })
                        .unwrap_or(idle);
                    dev_shared.await_device_change(applied, wait);
                }
                tracing::info!("audio thread stopping, closing its streams");
                drop(streams);
            })
            .map_err(|e| CoreError::Audio(format!("spawning audio thread: {e}")))?;

        // Worker: capture DSP + encode, and playback mixing.
        let worker_shared = shared.clone();
        let worker_config = config.clone();
        std::thread::Builder::new()
            .name("mumbleway-dsp".into())
            .spawn(move || {
                run_worker(worker_config, worker_shared, &mut on_frame);
            })
            .map_err(|e| CoreError::Audio(format!("spawning DSP thread: {e}")))?;

        Ok(Self {
            shared,
            _thread: thread,
        })
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

/// The output stream, and the input stream when there is one.
///
/// `None` is the listening state: output alive, nothing captured. See
/// [`AudioShared::capture_wanted`].
type Streams = (Option<cpal::Stream>, cpal::Stream);

/// Builds the capture half.
///
/// **Split out because the *discovery* has to be conditional and not merely the
/// build.** An iOS session in `.playback` has no input device at all, so
/// `pick_input` answers `None`; with this inline, that failed the whole open —
/// output included — before any flag was consulted, and the listening state
/// would have been unreachable rather than merely unused.
fn build_input_stream(config: &AudioConfig, shared: &Arc<AudioShared>) -> Result<cpal::Stream> {
    let host = cpal::default_host();
    let input = pick_input(&host, config.input_device.as_deref())
        .ok_or_else(|| CoreError::Audio("no input device available".into()))?;
    let in_cfg = input
        .default_input_config()
        .map_err(|e| CoreError::Audio(format!("input config: {e}")))?;
    let in_rate = in_cfg.sample_rate();
    let in_channels = in_cfg.channels() as usize;

    // What the hardware actually offered, by name and format.
    //
    // Two separate faults have now turned on exactly these numbers — a device
    // reporting zero input channels, and a phone opening a route that captures
    // nothing — and in both cases the app could only say that audio had failed,
    // not what it had been handed. A device name here also settles which of
    // several possible microphones a helmet headset actually attached to.
    tracing::info!("input '{}' at {} Hz, {} ch", input, in_rate, in_channels);
    // Published as well as logged, so the panel can say which microphone the
    // engine is really on. See `AudioShared::input_rate`.
    shared.set_input_rate(in_rate);

    // **A new stream is three seconds of artefacts.** Opening an input
    // produces clicks and whatever the device had buffered, and those are
    // broadband transients with fast attacks — the shape the tap detector
    // exists to find. See `SETTLE_MS` in `tap_phone`.
    shared.tap_phone.lock().begin_settling();

    let cap_shared = shared.clone();
    let mut in_resampler = Resampler::new(in_rate, SAMPLE_RATE);
    let mut mono_scratch: Vec<f32> = Vec::with_capacity(2048);
    let mut resampled: Vec<f32> = Vec::with_capacity(2048);

    input
        .build_input_stream(
            in_cfg.config(),
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                // Proof of life for the watchdog. A counter rather than a
                // clock: this runs on the audio thread every few milliseconds
                // for the whole of a call, and reading the time there is work
                // the watchdog can do for itself, off the hot path.
                cap_shared.capture_ticks.fetch_add(1, Ordering::Relaxed);

                interleaved_to_mono(data, in_channels, &mut mono_scratch);
                resampled.clear();
                in_resampler.process(&mono_scratch, &mut resampled);

                // **Digital silence while the devices are open is a dead
                // stream, and nothing else.**
                //
                // A real microphone in a silent room sits tens of decibels
                // above bit-exact zero, so this is unambiguous: the device is
                // not delivering. It is counted here rather than in the
                // worker because the worker is not fed at all while listening,
                // which is exactly the state pocket mode spends its time in
                // and exactly where the fault was reported.
                //
                // **The fault it recovers from is in `AudioSession.swift`'s
                // own words**: "deactivating stops the audio unit and
                // interrupts the stream the engine has open on it". That
                // happens on every tap-to-stop on a Bluetooth route, and
                // nothing told the engine — so the microphone and the
                // *speaker* were both dead, which a rider reported as capture
                // stopping and then nothing at all: no cue, and no taps heard
                // on either microphone.
                //
                // A backstop, not the mechanism: the platform now says when it
                // has rebuilt its session. This catches the causes nobody has
                // thought of, which on this feature has been most of them.
                cap_shared.watch_for_dead_input(&resampled);

                // **The gesture listens here, before the chain and whether or
                // not the chain runs.**
                //
                // Which microphone this is depends on the state, and that is
                // the whole design: the helmet's while capturing — a rider can
                // tap their helmet to stop talking without a hand off the bars
                // — and the phone's own while listening, which is the only
                // microphone there is in that state.
                //
                // Cheap enough for the audio thread: a peak over each
                // millisecond, one multiply to move a trailing average, and a
                // comparison. The lock is uncontended but for a panel reading
                // the counters once a second.
                if cap_shared.tap_detection_enabled() && cap_shared.phone_mic() {
                    let mut banked = false;
                    // **One detector, and it listens to the phone's own
                    // microphone only.**
                    //
                    // There was a second path for the helmet's microphone and
                    // it is gone, on a rider's instruction after four builds
                    // of it: *"researching more about this makes tapping on
                    // helmet a very unpredictable exercise"*. The last reading
                    // from the stage lamps said the same thing — margin and
                    // rise reached, nothing ever armed — because a hands-free
                    // link's AGC and codec smear the one quantity a strike is
                    // recognised by. `docs/CAPTURE_ON_DEMAND.md` has what was
                    // tried, including the 100–280 Hz shell-resonance front
                    // end that was written and never shipped.
                    //
                    // So capture is released by silence instead, which is in
                    // `AppState`: thirty seconds in which the rider's voice
                    // would not have opened the gate, and the microphone goes
                    // back to the phone where tapping works.
                    let (gesture, run) = {
                        let mut d = cap_shared.tap_phone.lock();
                        // **What this app is playing, so the detector can stop
                        // listening while it plays it.** It sits before the
                        // canceller — in the listening state there is no chain
                        // at all — so our own acknowledgement would be heard as
                        // the next tap.
                        d.hear_own_output(cap_shared.output_level_db());
                        let gesture = d.push(&resampled, &mut banked);
                        (gesture, d.stats().run)
                    };
                    if banked {
                        // **A rising major triad, one note per tap**, so the
                        // sound says *which* tap landed rather than only that
                        // one did.
                        //
                        // This replaces a single 2 kHz click, and the comment
                        // that chose the click said a pitched blip at this
                        // spacing "reads as a chirp rather than as three
                        // separate acknowledgements". It does read as a chirp
                        // — that is now the point, because the chirp is the
                        // count. A rider asked for it in those terms.
                        //
                        // The third note usually loses to the capture cue that
                        // follows it a few milliseconds later, which is
                        // correct: that one answers the question this was only
                        // counting towards.
                        cap_shared.play_cue(if gesture.is_some() {
                            AudioCue::TapThree
                        } else if run >= 2 {
                            AudioCue::TapTwo
                        } else {
                            AudioCue::TapOne
                        });
                    }
                    if gesture.is_some() {
                        cap_shared.tap_gestures.fetch_add(1, Ordering::Release);
                    }
                }

                // **Only what the chain asked for reaches it.** In the
                // listening state this callback is hearing the phone's own
                // microphone purely to feel taps; none of it is transmitted,
                // recorded or processed, and the worker is simply not fed —
                // which keeps the bit-exact-zero watchdog meaning what it has
                // always meant, since it counts blocks that were *delivered*.
                if !cap_shared.capture_wanted() {
                    return;
                }

                let ready = {
                    let mut q = cap_shared.capture_queue.lock();
                    // Drop the oldest audio rather than growing without bound if the
                    // worker ever falls behind.
                    if q.len() + resampled.len() > MAX_QUEUED_INPUT_SAMPLES {
                        let excess = q.len() + resampled.len() - MAX_QUEUED_INPUT_SAMPLES;
                        let drop_count = excess.min(q.len());
                        q.drain(..drop_count);
                        cap_shared
                            .capture_dropped_samples
                            .fetch_add(drop_count as u64, Ordering::Relaxed);
                    }
                    q.extend(resampled.iter().copied());
                    q.len() >= FRAME_SIZE
                };
                // Only once there is a whole block to work on. A device period
                // shorter than 10 ms would otherwise wake the worker for a
                // partial block it is going to put straight back.
                if ready {
                    cap_shared.signal_work();
                }
            },
            {
                // A dead capture stream is the failure with no symptom: the
                // callback simply stops being called, so the level sits at
                // silence and everything downstream carries on as if the rider
                // were merely not speaking. Ask for the pair to be rebuilt.
                let err_shared = shared.clone();
                move |e| {
                    tracing::warn!("input stream error: {e}");
                    err_shared.request_reopen();
                }
            },
            None,
        )
        .map_err(|e| CoreError::Audio(format!("building input stream: {e}")))
}

fn start_tap_input(config: &AudioConfig, shared: &Arc<AudioShared>) -> Result<cpal::Stream> {
    let stream = build_input_stream(config, shared)?;
    stream
        .play()
        .map_err(|e| CoreError::Audio(format!("starting tap input: {e}")))?;
    Ok(stream)
}

fn build_streams(config: &AudioConfig, shared: &Arc<AudioShared>) -> Result<Streams> {
    let host = cpal::default_host();

    let output = pick_output(&host, config.output_device.as_deref())
        .ok_or_else(|| CoreError::Audio("no output device available".into()))?;
    let out_cfg = output
        .default_output_config()
        .map_err(|e| CoreError::Audio(format!("output config: {e}")))?;

    let out_rate = out_cfg.sample_rate();
    let out_channels = out_cfg.channels() as usize;

    tracing::info!(
        "output '{}' at {} Hz, {} ch",
        output,
        out_rate,
        out_channels,
    );

    // --- input, when it is wanted at all ----------------------------------
    //
    // Opened first so that a capture device which refuses takes the whole open
    // down with it, as it always has. Only a *deliberately* absent input half
    // is allowed through.
    // **An input is opened whenever there is a session, in either state.**
    //
    // It used to be opened only when the chain wanted it, because capture off
    // meant no input stream at all. The tap gesture changed that: in the
    // listening state the phone's own microphone is the only one there is, and
    // feeling a tap means hearing it.
    //
    // What distinguishes the states is now what the input is *for* rather than
    // whether it exists — see the callback. A device with no input at all is
    // still not an error while listening, because there is nothing the rider
    // needs from it but the gesture.
    let in_stream = match build_input_stream(config, shared) {
        Ok(stream) => Some(stream),
        Err(e) if !shared.capture_wanted() => {
            tracing::info!("listening with no input available: {e}");
            None
        }
        Err(e) => return Err(e),
    };

    // --- output -----------------------------------------------------------
    let play_shared = shared.clone();
    let mut out_resampler = Resampler::new(SAMPLE_RATE, out_rate);
    let mut pending: VecDeque<f32> = VecDeque::with_capacity(4096);
    let mut pull: Vec<f32> = Vec::with_capacity(2048);
    let mut converted: Vec<f32> = Vec::with_capacity(2048);
    // Two running totals that keep the echo reference honest about time: how
    // many frames the device has actually played, and how many 48 kHz samples
    // have been written into the reference. See the end of the callback.
    //
    // `u64` at 48 kHz overflows after six million years, so neither wraps.
    let (mut played, mut referenced) = (0u64, 0u64);

    let out_stream = output
        .build_output_stream(
            out_cfg.config(),
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let frames_needed = data.len() / out_channels.max(1);

                // Top up the device-rate buffer from the 48 kHz mix.
                while pending.len() < frames_needed {
                    let want = 480;
                    referenced += fill_output_block(&play_shared, want, &mut pull) as u64;
                    if pull.is_empty() {
                        break; // nothing to play; the rest becomes silence
                    }

                    converted.clear();
                    out_resampler.process(&pull, &mut converted);
                    pending.extend(converted.iter().copied());
                }

                // Volume is applied here rather than in the mixer so it covers
                // everything the user might be listening to: voice, the
                // loopback monitor and the test tone alike.
                let vol = 10f32.powf(play_shared.output_volume_db() / 20.0);
                let mut peak = 0.0f32;
                let mut underruns = 0u64;
                for frame in data.chunks_mut(out_channels.max(1)) {
                    let raw = match pending.pop_front() {
                        Some(v) => v,
                        None => {
                            // Nothing ready: this is a real gap in the audio,
                            // not silence anyone asked for.
                            underruns += 1;
                            0.0
                        }
                    };
                    let s = (raw * vol).clamp(-1.0, 1.0);
                    peak = peak.max(s.abs());
                    for ch in frame.iter_mut() {
                        *ch = s;
                    }
                }
                // Only a gap if somebody's audio was actually playing.
                //
                // Not "somebody is tracked": that includes a buffer still
                // filling to its target, which produces no audio deliberately
                // and does so at the start of every single utterance. Counting
                // that made this number rise with the buffer depth — so a
                // rider following it would keep increasing the setting, adding
                // delay, and watching the very reading they were chasing get
                // worse.
                if underruns > 0 && play_shared.playing_speakers.load(Ordering::Relaxed) > 0 {
                    play_shared
                        .underrun_samples
                        .fetch_add(underruns, Ordering::Relaxed);
                }
                play_shared.store_output_level(super::dsp::to_dbfs(peak));

                // **Keep the echo reference in step with the clock.**
                //
                // The device has now consumed `frames_needed` frames whatever
                // the mixers produced, so that much time has passed at the
                // speaker. Anything the loop above did not record was silence
                // the device played, and it belongs in the reference exactly as
                // much as the speech does — see `record_played_silence`.
                //
                // Running totals rather than per-callback arithmetic, because
                // the loop deliberately runs *ahead* to keep `pending` full:
                // per callback the two are meant to disagree, and only the
                // totals say whether the stream has actually fallen behind.
                played += frames_needed as u64;
                let owed = played * SAMPLE_RATE as u64 / out_rate.max(1) as u64;
                if owed > referenced {
                    record_played_silence(&play_shared, (owed - referenced) as usize);
                    referenced = owed;
                }

                // Ask for more only while somebody is actually streaming.
                // An empty queue is the normal state when nobody is talking,
                // and treating that as work to be done would put the wakeups
                // straight back at one per device period, for a mixer that has
                // nothing to mix. The first packet of a burst is covered by
                // `push_incoming` instead.
                if play_shared.active_speakers.load(Ordering::Relaxed) > 0
                    && play_shared.playback_queue.lock().len() < FRAME_SAMPLES * 3
                {
                    play_shared.signal_work();
                }
            },
            {
                // Both streams are rebuilt together, so either one dying is
                // enough to ask. Losing playback is at least audible, but it is
                // the same fault and the same cure.
                let err_shared = shared.clone();
                move |e| {
                    tracing::warn!("output stream error: {e}");
                    err_shared.request_reopen();
                }
            },
            None,
        )
        .map_err(|e| CoreError::Audio(format!("building output stream: {e}")))?;

    if let Some(s) = in_stream.as_ref() {
        s.play()
            .map_err(|e| CoreError::Audio(format!("starting input: {e}")))?;
    }
    out_stream
        .play()
        .map_err(|e| CoreError::Audio(format!("starting output: {e}")))?;

    Ok((in_stream, out_stream))
}

fn run_worker<F>(config: AudioConfig, shared: Arc<AudioShared>, on_frame: &mut F)
where
    F: FnMut(u64, Vec<u8>, bool) + Send + 'static,
{
    let mut processor = CaptureProcessor::new(config.noise_profile);
    let mut guard = FeedbackGuard::default();
    // Both are built whatever the setting, so switching between them mid-call
    // costs nothing and neither has to learn from scratch on every change.
    let mut expander = Expander::standard();
    let mut subtractor = SpectralSubtractor::new();
    // Holds the correction to the rider's gain across blocks. Worker-local, so
    // it starts at zero on every stream and cannot outlive the microphone it
    // was measured from.
    let mut clip_guard = ClipGuard::new();
    // Allocated once, like everything else this thread touches. It does no work
    // at all unless the diagnostics panel is asking for frames.
    let mut analyser = SpectrumAnalyser::new();
    let mut spectrum = SpectrumFrame::default();
    // Likewise allocated once and idle unless something is asking. 62 kB of
    // ring, filled with a mean of three per sample.
    let mut waveform = WaveformTap::new();
    let mut waveform_at = 0u64;
    // Built here, on the worker's own thread, before the first block: loading
    // the model takes tens of milliseconds and must not happen between two
    // deadlines.
    //
    // Which model, though, depends on where the startup probe left the ladder —
    // and asking now is what keeps the common case off the swap path below. A
    // device the probe already put on `SimpleModel` builds the cheap one once,
    // here, instead of building the expensive one and then rebuilding it
    // between two deadlines on the first block that misses.
    let mut enhancer = Enhancer::new();
    if super::probe::start_rung().is_some_and(|r| r.simple_model()) {
        enhancer.use_simple_model();
    }
    let mut encoder = match VoiceEncoder::new(config.quality) {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("cannot create Opus encoder: {e}");
            return;
        }
    };

    // What the encoder was last told to protect against; see the poll below.
    // Starts at the value VoiceEncoder::new sets, so the first poll only calls
    // through if the link has already said something different.
    let mut protection: u8 = 10;

    // What the encoder was last told to aim for. Starts where `VoiceEncoder`
    // put it, so the first poll only calls through if a server has said
    // something tighter.
    let mut bitrate: u32 = config.quality.bitrate() as u32;

    // Owned by the worker and published as a snapshot once per block. Keeping
    // the running totals here rather than behind the shared lock means one
    // lock per block instead of one per stage, and the accumulator is never
    // read half-updated.
    let mut timings = StageTimings::default();
    // What this device has had to give up to meet the deadline. Owned here
    // because the deadline is the block's, not any one stage's.
    //
    // Started where the startup probe left it, when there was one. The ladder
    // still owns everything after that and still only falls — see
    // `super::probe`.
    let mut relief = match super::probe::start_rung() {
        Some(rung) => {
            tracing::info!(
                "starting at relief rung {} from the startup probe",
                rung.index()
            );
            ReliefLadder::starting_at(rung)
        }
        None => ReliefLadder::default(),
    };

    // The ladder's second condition, sampled once a second.
    //
    // **Not every block.** `process_usage` reads `/proc/self/stat` on Android
    // and makes two Mach calls on Apple; at 100 blocks a second that would be
    // a measurement costing more than several of the stages it exists to
    // protect. A second is also the shortest interval the reading means
    // anything over, since it is a rate between two samples.
    let mut cpu_sampled_at = std::time::Instant::now();

    let mut block = vec![0.0f32; FRAME_SIZE];
    let mut echo_ref: Vec<f32> = Vec::with_capacity(FRAME_SIZE);
    let mut coupling = super::coupling::EchoCoupling::new();
    // Last block's verdict, for the echo measurement above: this block has not
    // been judged when that measurement is taken.
    let mut was_speaking = false;
    let mut frame: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES);
    let mut sequence: u64 = 0;
    let mut was_transmitting = false;
    // Voice activation's release envelope; see where they are spent.
    let mut hold_left: usize = 0;
    let mut fade_left: usize = 0;
    // Voice activation's *attack* protection, and the stage that gives the
    // delay back once a phrase is under way. See [`super::paydown`].
    let mut onset_delay = Paydown::new();

    // Recorded blocks waiting to learn whether they were transmitted. See the
    // release point below for why they cannot be written where they are taken.
    let mut pending_record: VecDeque<Recorded> = VecDeque::new();
    let mut pending_samples: usize = 0;

    // Consecutive capture blocks that were bit-exact zero. See the check below.
    let mut silent_blocks: u32 = 0;

    let mut mix_scratch = Vec::new();
    let mut mixed = Vec::new();

    while shared.is_running() {
        let mut did_work = false;

        // --- capture path -------------------------------------------------
        loop {
            // **Playback gets its turn before every capture block, not after
            // the backlog.**
            //
            // This loop drains the whole capture queue, and the playback path
            // is at the bottom of the iteration — so for as long as capture is
            // behind, nothing refills `playback_queue`. That is survivable
            // when a block costs well under its 10 ms and fatal when it does
            // not: the output callback holds three frames, 60 ms, so a backlog
            // of seven blocks on a phone spending 10 ms each is already longer
            // than the audio in hand, and the speaker stutters.
            //
            // It is also self-feeding. CPU pressure makes capture fall behind,
            // a longer backlog makes the capture phase longer, and the longer
            // it runs the further playback starves — which is why this appears
            // on the OPPO, the device whose blocks are at budget, and on no
            // desktop.
            //
            // The ordering is the fix and it is also the right priority. A
            // stuttering speaker is a call the rider cannot follow; a late
            // capture block costs transmit quality, which the relief ladder
            // already exists to trade away. Topping up first costs the capture
            // path one queue check per block.
            // `did_work` too, or a wakeup that only refilled playback looks
            // idle and the worker goes back to sleep having done something.
            if shared.playback_queue.lock().len() < FRAME_SAMPLES * 3 {
                mix_speakers(&shared, &mut mix_scratch, &mut mixed);
                did_work |= !mixed.is_empty();
            }

            let backlog_ms;
            {
                let mut q = shared.capture_queue.lock();
                if q.len() < FRAME_SIZE {
                    break;
                }
                // Measured before this block is taken out, so it is "what was
                // waiting", not "what is left".
                backlog_ms = q.len() as f32 * 1000.0 / SAMPLE_RATE as f32;
                for slot in block.iter_mut() {
                    *slot = q.pop_front().unwrap_or(0.0);
                }
            }
            did_work = true;

            if shared.take_stage_timings_reset() {
                timings.reset();
            }
            // Two clocks: one that splits between stages and one that spans the
            // whole iteration. The difference between the sum of the splits and
            // the span is what nothing here is holding a stopwatch on —
            // scheduling, mostly — and telling those apart is the entire point.
            // See `timing.rs`.
            let block_started = Instant::now();
            let mut lap = Lap::new();

            // Microphone gain goes in ahead of the DSP chain, so the level
            // meter, the gate and the far end all see the same signal.
            //
            // The rider's setting plus whatever the clip guard is holding back.
            // The trim is only ever negative and never takes the total below
            // unity; the guard's own comment has the reasoning, and the short
            // version is that clipping happens *here*, so it is the only place
            // it can be prevented. `input_gain_db()` is left alone — the slider
            // keeps the rider's number and is what gets saved.
            let user_gain_db = shared.input_gain_db();
            let gain = 10f32.powf((user_gain_db + clip_guard.trim_db()) / 20.0);
            if (gain - 1.0).abs() > 1e-3 {
                for s in block.iter_mut() {
                    *s *= gain;
                }
            }

            // One index per block, taken before any of the work, so the
            // analyser's arming and its cadence are decided from the same
            // number the rest of this iteration uses.
            // What the microphone is actually delivering, before anything of
            // ours reads it.
            //
            // **Nothing watched this until 2026-08-10, and it cost an
            // evening.** The meter beside the gain slider reads
            // `analysis.level_db`, which is measured *after* RNNoise and the
            // profile filters — so it can sit comfortably below full scale
            // while the input is pinned at it. A rider overdriving the
            // microphone had no way to find out, and the natural conclusion is
            // that the suppression is broken.
            //
            // Worse, `record.rs` clamps to ±1.0 on the way to i16, so a
            // diagnostic recording of an overdriven input comes back visibly
            // clipped with nothing to say it was clipped on the way in rather
            // than by the chain.
            let mut peak = 0.0f32;
            let mut clipped = 0u32;
            let mut sum_sq = 0.0f64;
            for &s in block.iter() {
                let a = s.abs();
                if a > peak {
                    peak = a;
                }
                if a >= 0.999 {
                    clipped += 1;
                }
                sum_sq += (s as f64) * (s as f64);
            }
            shared.note_input_peak(peak, clipped);

            // Fed the count measured *after* the gain, which is what makes this
            // a reading of the gain in force rather than of the microphone
            // alone. One block of delay before the correction reaches the
            // multiply above — 10 ms, which is a fade rather than a lag.
            clip_guard.observe(clipped, user_gain_db);

            // **The meter shows the microphone, not the chain's opinion of
            // it.** This used to be `analysis.level_db`, measured after
            // RNNoise and the profile filters — so the bar beside the gain
            // slider could sit comfortably below full scale while the input
            // was pinned at it, and an overdriven microphone was invisible to
            // the one control that exists to set the input level. A rider
            // setting gain by that meter was reading the output of the very
            // thing the gain feeds.
            //
            // The post-suppression level has not gone anywhere: it is still in
            // `ChainStatus`, where the gate's own numbers live and where it is
            // comparable with the floor and the threshold beside it.
            let rms = (sum_sq / block.len() as f64).sqrt() as f32;
            shared.store_level(if rms > 0.0 {
                (20.0 * rms.log10()).max(SILENT_DB)
            } else {
                SILENT_DB
            });

            let block_index = shared.next_block_index();
            // Given up by the performance ladder before the enhancer is, and
            // given up *here* rather than only on screen: the panel asking for
            // frames is what makes these transforms happen at all, so refusing
            // them in the core is what actually saves the work. The panel puts
            // a message where the analyser was.
            let analysing = shared.spectrum_wanted(block_index) && !relief.level().skip_analyser();
            // One rung above switching the analyser off: the bars stop easing
            // down and sit where each frame puts them. Set every block rather
            // than on the step, because a device that started part-way down
            // from the startup probe never sees a step at all.
            analyser.set_skip_decay(relief.level().skip_analyser_decay());
            if analysing {
                analyser.push(TAP_RAW, &block);
            }

            // The classifier's window, from the same place the analyser's raw
            // trace comes from: after input gain and before anything else. It
            // has to be the microphone rather than the suppressor's output,
            // because disagreeing with the suppressor is the entire reason a
            // model is here — see `docs/MUSIC_GATE.md`.
            if shared.waveform_wanted(block_index) {
                waveform.push(&block);
                // Published about once a second. The reader wants a window
                // every few seconds and copying 62 kB more often than that is
                // work with nobody to read it.
                if waveform.ready() && block_index >= waveform_at + 100 {
                    if let Some(frame) = waveform.frame() {
                        shared.publish_waveform(frame);
                        waveform_at = block_index;
                    }
                }
            } else if waveform.ready() {
                // Nobody is asking any more. Dropped rather than kept, so a
                // reader that comes back in an hour is not handed an hour-old
                // window as if it were now.
                waveform.reset();
            }

            // Take the matching stretch of what was played, so the canceller
            // has a reference for this block. Short-fill with silence rather
            // than stalling: a missing reference simply means nothing to cancel.
            echo_ref.clear();
            {
                let mut echo = shared.echo_reference.lock();
                for _ in 0..FRAME_SIZE {
                    match echo.pop_front() {
                        Some(s) => echo_ref.push(s),
                        None => break,
                    }
                }
            }
            // **How much of the reference was real**, before the zero-fill
            // below hides the difference. A short read is not the same as a
            // quiet far end: it is the queue running dry, which splices silence
            // into the reference that was never played and moves every
            // alignment measured afterwards. It goes in the decision log
            // because a recording arrived that could not be explained without
            // it — see `record::Recorded::echo_ref_samples`.
            let echo_ref_had = echo_ref.len();
            echo_ref.resize(FRAME_SIZE, 0.0);

            // **Before anything cancels it, which is the whole point.**
            //
            // How much of what the speaker played comes back into the
            // microphone. Measured here it is a property of the phone and the
            // room; measured a line later it would be a property of our own
            // canceller, which `erle_db` already reports.
            //
            // The question it answers is whether the *platform* is cancelling
            // underneath us — which Android's `VOICE_COMMUNICATION` capture
            // preset switches on, and which no API reliably reports because
            // pre-processing inside the audio HAL is invisible to the effects
            // framework. A phone's speaker and microphone are inches apart, so
            // an implausibly quiet return is the evidence. See
            // `super::coupling`.
            // The gain this chain put on the microphone is handed over so it
            // can be taken back off: a rider on +30 dB of input gain would
            // otherwise be measuring their own slider and calling it a room.
            // The previous block's verdict, because this one has not been
            // judged yet — the analysis happens further down. One block of lag
            // on a decision that lasts a syllable.
            coupling.push(
                &block,
                &echo_ref,
                user_gain_db + clip_guard.trim_db(),
                was_speaking,
            );

            // Picked up here rather than at construction so the switch takes
            // effect on the next block instead of the next restart.
            let want_profile = shared.noise_profile();
            if want_profile != processor.profile() {
                processor.set_profile(want_profile);
            }

            let want_aec = shared.echo_cancellation_enabled();
            if want_aec != processor.echo_cancellation_enabled() {
                processor.set_echo_cancellation(want_aec);
            }
            // Polled with everything else the ladder decides, so a rung taken
            // mid-call takes effect on the next block rather than the next
            // restart.
            // The rung halves the filter and the tail below the ladder shortens
            // it further; `aec_taps` is both of those resolved into one number,
            // so nothing here has to know which of them last had the say.
            let want_taps = relief.aec_taps();
            if want_taps != processor.aec_taps() {
                processor.set_aec_taps(want_taps);
            }

            // Taken *before* the chain touches it, and this ordering is the
            // whole point of the feature. Recording the output would record
            // what the suppression already decided, and the question being
            // asked is whether those decisions are right — which cannot be
            // answered from audio the decisions have already been applied to.
            // Everything downstream can be reproduced from this block and the
            // log line beside it; nothing can reproduce the block itself.
            //
            // The copy is only made while a rider has explicitly turned
            // recording on, and this is the worker rather than the device
            // callback, so an allocation here cannot miss a hardware deadline.
            let raw = if shared.is_diagnostic_recording() {
                Some(block.clone())
            } else {
                None
            };

            // **Is the microphone still there?**
            //
            // Bit-exact zero, not "quiet". A real microphone in a silent room
            // returns a floor of dither and self-noise tens of dB above this;
            // a block where every sample is precisely 0.0 is not a quiet room,
            // it is no microphone at all.
            //
            // Worth its own check because the platform does not report it.
            // Android stops handing a process microphone data when it loses the
            // state that permits it — a foreground service ending, another app
            // taking the input — and hands it **silence rather than an error**,
            // so every call succeeds and every block arrives on time. A ride on
            // an OPPO recorded 8.5 minutes of digital zero this way, rotating
            // through three files, and reached us as "the noise gate would not
            // open". Nothing in the chain could have said otherwise: every
            // stage below this line was working perfectly on the silence it was
            // given.
            //
            // Warned about once per run of silence rather than per block, and
            // again when it comes back, so the log carries the two edges and
            // not thirty thousand lines between them.
            let silent = block.iter().all(|s| *s == 0.0);
            shared.note_input_block(silent);
            if silent {
                silent_blocks += 1;
                if silent_blocks == SILENT_BLOCKS_BEFORE_WARNING {
                    tracing::warn!(
                        "the microphone has returned digital silence for {} ms — \
                         nothing downstream of this can transmit",
                        SILENT_BLOCKS_BEFORE_WARNING * 10
                    );
                }
            } else {
                if silent_blocks >= SILENT_BLOCKS_BEFORE_WARNING {
                    tracing::info!(
                        "the microphone is back after {} ms of digital silence",
                        silent_blocks * 10
                    );
                }
                silent_blocks = 0;
            }

            timings.record(Stage::Input, lap.split());

            // **The first thing that alters the audio, and it goes here.**
            //
            // Late enough that every raw tap above it still sees the
            // microphone -- the analyser's grey trace, the classifier's
            // window, and above all the diagnostic recorder's copy, three
            // lines up. **This was wrong when it first shipped**: the enhancer
            // ran before that clone, so recordings were of enhanced audio, and
            // the comment sitting here claimed the opposite. Every measurement
            // in `docs/MUSIC_GATE.md` is made from `.s16` files on the
            // assumption that they are the microphone; a recorder that
            // silently captured something else would have invalidated the
            // corpus without a single symptom. `core/src/audio/record.rs`
            // exists because that has happened to this project once already.
            //
            // Early enough that everything which reads a *level* reads the
            // enhanced one -- the floor tracker, the gate, the AGC and the
            // profile chooser are all below this line.
            //
            // The classifier is deliberately on the raw side. It is looking
            // for the background, and this removes the background; fed the
            // output of the enhancer it would never hear music again.
            //
            // **The echo canceller runs first, ahead of the enhancer.**
            //
            // It used to run after, and that was wrong in a way that took a
            // recording from a real room to see. An NLMS filter learns a
            // *linear, time-invariant* map from the reference to the echo, and
            // that is the only reason a thousand coefficients can describe a
            // room. DeepFilterNet is neither: it applies a per-frame, per-band
            // gain mask from its own SNR estimate, and below
            // `deepfilter::MIN_DB` it returns an exact zero frame. Put that in
            // front of the filter and there is no fixed set of taps that models
            // what it sees — the target moves every frame, the filter chases it,
            // and the coefficients it settles on are wrong for the next one.
            //
            // The zero-mask branch is the worst of it: the canceller sees no
            // error at all, reads that as perfect cancellation, and snapshots a
            // filter that is doing nothing as its best-known-good.
            //
            // Every production canceller is ahead of noise suppression for this
            // reason — WebRTC puts AEC3 first in the capture chain, SpeexDSP
            // says so in as many words. The comment that used to sit here
            // flagged the ordering as "worth watching if echo behaviour
            // changes"; it changed, and this is the answer.
            //
            // Nothing else moves. The raw taps — the recorder, the classifier,
            // the analyser's grey trace — are all above both stages, and every
            // stage that reads a *level* is below both.
            processor.cancel_echo(&mut block, &echo_ref);
            // Kept as well as recorded: the ladder needs this block's figure,
            // and `timings` is a running total the panel can reset underneath
            // it. See `relief::AecCut`.
            let echo_us = lap.split();
            timings.record(Stage::Echo, echo_us);
            // Read here, while they describe this block: the recorder is
            // written further down, after the transmit decision.
            let (aec_lag, aec_conf, aec_spread, _) = processor.aec_alignment();

            // **The room, measured before the enhancer removes it.**
            //
            // The profile chooser needs to know how noisy the rider's
            // surroundings are, and after the enhancer there is nothing left to
            // measure: its residue is intermittent, so the minimum-statistics
            // floor downstream latches onto the silence between bursts. On
            // three real recordings that floor read -72, -79 and -117 dBFS, and
            // the -117 was the noisiest of the three — a chooser keyed on it
            // picks the lightest profile for the loudest road. Taken here the
            // same tracker reads -53, -53 and -20, in the order a listener
            // would put them.
            //
            // One `rms` over 480 samples, unconditionally: it is a few hundred
            // nanoseconds against a 10 ms budget, and a flag that can be wrong
            // costs more than it saves.
            // Fully qualified: a local `rms` binding shadows the function
            // further up this loop, and `to_dbfs` is not imported here.
            processor.set_room_level_db(super::dsp::to_dbfs(super::dsp::rms(&block)));
            enhancer.process(&mut block);
            // What the model stood down by, passed on so the suppressor does
            // not spend the next 150 ms undoing it. See
            // `CaptureProcessor::set_onset_relief`.
            processor.set_onset_relief(enhancer.onset_relax());
            timings.record(Stage::Enhancer, lap.split());

            let analysis = processor.suppress(&mut block);
            if analysing {
                analyser.push(TAP_PRE_GATE, processor.pre_gate());
            }
            timings.record(Stage::Suppression, lap.split());

            if raw.is_none() && !pending_record.is_empty() {
                // Recording stopped. The blocks still waiting have no answer
                // coming and never will, so they go rather than being written
                // with a guess.
                pending_record.clear();
                pending_samples = 0;
            }
            if let Some(samples) = raw {
                pending_samples += samples.len();
                pending_record.push_back(Recorded {
                    // Filled in once this block's audio has reached the
                    // transmit decision, which is not this iteration.
                    transmitting: false,
                    mode: 0,
                    muted: false,
                    gain_db: 0.0,
                    samples,
                    speaking: analysis.speaking,
                    gate_open: analysis.gate_open,
                    vad: analysis.vad,
                    snr_db: analysis.snr_db,
                    level_db: analysis.level_db,
                    floor_db: analysis.noise_floor_db,
                    harmonicity: analysis.harmonicity,
                    modulation: analysis.modulation,
                    // What the block went through, not what the rider asked
                    // for: under `Auto` those are different, and the one that
                    // explains the audio is this one.
                    profile: analysis.effective_profile as u8,
                    route: shared.route(),
                    // What the canceller had and what it did with it. Read
                    // `echo_ref_samples` first: a filter with no reference
                    // cannot have cancelled anything, and until this column
                    // existed there was no way to tell that apart from a filter
                    // that had one and failed.
                    echo_ref_samples: echo_ref_had as u16,
                    aec_on: processor.echo_cancellation_enabled(),
                    erle_db: analysis.erle_db,
                    aec_lag_ms: aec_lag,
                    aec_confidence: aec_conf,
                    aec_spread_ms: aec_spread,
                    aec_taps: processor.aec_taps() as u16,
                    aec3: processor.aec_is_aec3(),
                });
            }

            // After the canceller, on whatever survived it, and with the same
            // reference: the guard's whole job is the part that could not be
            // modelled and subtracted.
            guard.set_mode(shared.feedback_mode());
            // Given up by the performance ladder, after the enhancer has bent
            // as far as it will and after the pitch search: on a headset there
            // is no acoustic path from the speaker back to the microphone and
            // this is doing nothing at all, but on a speakerphone it is
            // insurance against howl — which is why it goes before RNNoise and
            // not before the pitch search.
            if !relief.level().skip_feedback() {
                guard.process(&mut block, &echo_ref);
            }
            timings.record(Stage::Feedback, lap.split());

            // De-hissing last of the reductions, and before the level is
            // published: everything above it either removes a correlated signal
            // or ducks, and what is left over is the stationary floor this is
            // for. Placed ahead of the meters so the rider sees the level that
            // will actually be transmitted.
            match DehissMode::from_index(shared.dehiss_mode()) {
                DehissMode::Off => {}
                DehissMode::Expander => {
                    expander.process(&mut block, analysis.level_db, analysis.noise_floor_db);
                }
                DehissMode::Spectral => {
                    // Learning is gated on the detector rather than on a timer:
                    // a spectrum learned while somebody is talking has their
                    // voice subtracted out of everything that follows.
                    subtractor.process(&mut block, analysis.speaking);
                }
            }
            timings.record(Stage::Dehiss, lap.split());

            shared.store_threshold(analysis.activation_threshold_db);
            shared.store_noise_floor(analysis.noise_floor_db);
            shared
                .speech_detected
                .store(analysis.speaking, Ordering::Relaxed);

            let mode = shared.transmit_mode();
            let open = match mode {
                TransmitMode::Continuous => true,
                TransmitMode::PushToTalk => shared.transmitting.load(Ordering::Relaxed),
                TransmitMode::VoiceActivity => analysis.speaking,
            };

            // Hand the envelope below audio from 80 ms ago, so a gate opening
            // on this block opens on the sound that led into it rather than on
            // whatever is left by the time the detector has made up its mind.
            //
            // Only in voice-activated mode. The other two modes have no
            // threshold to be late for, and delaying them would buy nothing
            // and cost 80 ms of every conversation.
            let mut priming = false;
            if mode == TransmitMode::VoiceActivity {
                priming = delay_for_transmit(&mut onset_delay, &mut block, shared.is_muted());
            } else if !onset_delay.is_empty() {
                onset_delay.clear();
            }
            // What the delay line is actually holding right now, which is no
            // longer a constant — the pay-down drains it from 240 ms towards
            // 60 during a phrase. The recorder's pairing below reads this
            // rather than a fixed look-ahead.
            let held_samples = onset_delay.held_samples();

            let allowed = if priming {
                false
            } else if shared.is_muted() {
                // Mute is immediate and absolute. Fading out of it would send
                // the tail of whatever the rider muted themselves to stop
                // sending, which is the one thing mute must never do.
                hold_left = 0;
                fade_left = 0;
                false
            } else if mode == TransmitMode::VoiceActivity {
                // Voice activation cuts on a threshold, and a threshold lands
                // mid-word: the quiet consonant that ends a sentence sits below
                // it, so "right" arrives as "righ" and the listener is left
                // waiting for a word that was sent. So the gate does not slam.
                // It stays fully open for a while after the level drops, then
                // closes over a ramp — long enough to carry a word's tail,
                // short enough that a rider who stops talking is not still
                // broadcasting a second later.
                if open {
                    // **From the delay line, not from a constant.** The hold is
                    // sized so the listener gets `VAD_TAIL_MS` of audio after
                    // the detector drops, and the envelope is applied to audio
                    // older than the decision driving it — so the hold has to
                    // be the tail *plus* however far behind the audio is. That
                    // was a constant while the delay was, and the pay-down
                    // makes it vary from 240 ms down to 200 within a phrase.
                    // Leaving it fixed would have delivered a tail between 200
                    // and 380 ms depending on how far through the sentence the
                    // rider was — quietly spending airtime the hangover
                    // measurement says is already 17% of what goes out.
                    hold_left = VAD_TAIL_SAMPLES + held_samples.saturating_sub(VAD_FADE_SAMPLES);
                    fade_left = VAD_FADE_SAMPLES;
                }
                let mut sending = false;
                for s in block.iter_mut() {
                    let gain = if open {
                        1.0
                    } else if hold_left > 0 {
                        hold_left -= 1;
                        1.0
                    } else if fade_left > 0 {
                        fade_left -= 1;
                        // Linear to zero. The ramp is applied per sample rather
                        // than per block so it cannot be heard as a staircase.
                        fade_left as f32 / VAD_FADE_SAMPLES as f32
                    } else {
                        0.0
                    };
                    if gain > 0.0 {
                        sending = true;
                    }
                    *s *= gain;
                }
                sending
            } else {
                open
            };

            // One recorded block released per iteration, stamped with the
            // decision that was actually made about *its* audio.
            //
            // In voice-activated mode that decision is late by the look-ahead:
            // the delay line hands the envelope older audio, so what was just
            // decided applies to what was captured earlier. Writing `allowed`
            // against the block that produced it would put every boundary in
            // the log that far early — the same interval the look-ahead exists
            // to recover, so the error would look exactly like the fix working.
            // The queue holds each block back by precisely the delay its audio
            // was subject to.
            //
            // **Read from the delay line rather than from a constant.** It was
            // `ONSET_LOOKAHEAD_SAMPLES`, which was correct while the delay was
            // fixed and is not any more: the pay-down drains it from 240 ms
            // towards 60 during a phrase, so a constant would drift the log by
            // up to 180 ms exactly where the interesting boundaries are.
            //
            // The pairing is close rather than exact, and the reason is worth
            // knowing: the pay-down repays by *deleting* pitch periods, so a
            // few captured blocks never reach the wire at all and their
            // decision is attributed to a neighbour. The smear is bounded by
            // the block size. `speaking` is unaffected — it is stamped at
            // capture from that block's own analysis.
            let ready = mode != TransmitMode::VoiceActivity
                || pending_record
                    .front()
                    .is_some_and(|f| pending_samples >= held_samples + f.samples.len());
            if ready {
                if let Some(mut entry) = pending_record.pop_front() {
                    pending_samples -= entry.samples.len();
                    entry.transmitting = allowed;
                    // Stamped here rather than at capture, with `transmitting`
                    // and for the same reason: these are the two settings that
                    // can make `allowed` false whatever the chain measured, so
                    // they belong against the decision, not against the audio
                    // 80 ms earlier that the decision was made about.
                    entry.mode = mode as u8;
                    entry.muted = shared.is_muted();
                    entry.gain_db = shared.input_gain_db();
                    shared.record_block(entry);
                }
            }

            // Everything the chain worked out on the way to that decision,
            // published so the diagnostics panel can say which stage stopped
            // the rider being heard rather than only that they were not.
            //
            // Unconditional. It is a few dozen bytes behind an uncontended
            // lock, and paying it always is cheaper than the class of bug where
            // the dots are stale because the analyser happened to be disarmed.
            let aec_align = processor.aec_alignment();
            let restore_cost = processor.restore_cost_ms();
            was_speaking = analysis.speaking;
            shared.publish_chain_status(ChainStatus {
                warming_up: analysis.warming_up,
                vad_says_speech: analysis.vad_says_speech,
                snr_says_speech: analysis.snr_says_speech,
                gate_open: analysis.gate_open,
                would_pass_voice_activated: analysis.speaking,
                transmitting: allowed,
                muted: shared.is_muted(),
                erle_db: analysis.erle_db,
                aec_enabled: processor.echo_cancellation_enabled(),
                aec_shortened: processor.short_aec(),
                aec_lag_ms: aec_align.0,
                aec_confidence: aec_align.1,
                aec_spread_ms: aec_align.2,
                aec_window_ms: aec_align.3,
                aec3: processor.aec_is_aec3(),
                harmonicity: analysis.harmonicity,
                voiced_threshold: analysis.voiced_threshold,
                agc_gain_db: analysis.agc_gain_db,
                floor_held: analysis.floor_held,
                floor_held_ms: analysis.floor_held_ms,
                floor_watchdog_trips: analysis.floor_watchdog_trips,
                erl_db: coupling.get().map(|c| c.erl_db),
                erl_blocks: coupling.get().map(|c| c.blocks as u32).unwrap_or(0),
                auto_snr_db: processor.latched_snr_db(),
                restore_gain_db: analysis.restore_gain_db,
                restore_centre_hz: analysis.restore_centre_hz,
                restore_peak_ms: restore_cost.0,
                restore_filter_ms: restore_cost.1,
                restore_q: super::denoise::RESTORE_Q,
                restore_max_db: super::denoise::RESTORE_MAX_DB,
                auto_snr_helmet_below_db: super::denoise::SNR_HELMET_BELOW_DB,
                auto_snr_standard_below_db: super::denoise::SNR_STANDARD_BELOW_DB,
                input_trim_db: clip_guard.trim_db(),
                level_db: analysis.level_db,
                noise_floor_db: analysis.noise_floor_db,
                activation_threshold_db: analysis.activation_threshold_db,
                // What is in force, not what was asked for. With Auto selected
                // the two differ, and the one worth showing is the one the
                // audio actually went through — a rider who cannot see where
                // Auto landed cannot tell a bad choice from a bad chain.
                profile: analysis.effective_profile as u8,
                transmit_mode: mode as u8,
                dehiss_mode: shared.dehiss_mode(),
                feedback_mode: shared.feedback_mode() as u8,
                enhancer_on: enhancer.active(),
                enhancer_gave_up: enhancer.gave_up(),
                enhancer_worst_us: enhancer.timing().0,
                enhancer_effort: enhancer.effort().index(),
                // The enhancer's own answer, not the setting's. Those differ on a
                // single-core device and while the ladder is stepping, and the
                // panel is asked what is running.
                enhancer_simple_model: enhancer.simple_model(),
                relief: relief.level().index(),
            });

            // Loopback monitoring: hear exactly what would be transmitted.
            //
            // Below the gate rather than above it, so the release envelope is
            // in what the rider hears. The microphone test is the one place
            // anybody can judge whether the tail is long enough, and a monitor
            // that bypassed it would be answering a different question.
            if shared.is_monitoring() {
                let mut q = shared.monitor_queue.lock();
                if q.len() + block.len() <= MAX_QUEUED_OUTPUT_SAMPLES {
                    q.extend(block.iter().copied());
                }
            }

            // The last tap, and the only one that has to be taken whether or
            // not this block is going anywhere. A flat sent trace beside two
            // moving ones is the single most useful thing this display shows —
            // it is the gate closing, visible — and taking the tap only when
            // transmitting would draw the last thing that *was* sent instead,
            // frozen, which looks like the analyser has hung.
            //
            // Pre-Opus: this is what the encoder is handed, not what comes out
            // of it.
            if analysing {
                analyser.push(TAP_SENT, &block);
                if analyser.due(block_index) {
                    analyser.analyse(&mut spectrum, allowed);
                    shared.publish_spectrum(spectrum);
                }
            }

            timings.record(Stage::Transmit, lap.split());

            frame.extend_from_slice(&block);
            if frame.len() >= FRAME_SAMPLES {
                // Apply `shared.protection_percent()`, which is pinned at 100%
                // expected packet-loss protection (`MIN_PROTECTION_PCT =
                // MAX_PROTECTION_PCT = 100`) rather than adapting dynamically
                // to link loss; see `MIN_PROTECTION_PCT` for why.
                let want = shared.protection_percent();
                if want != protection && encoder.set_packet_loss_perc(want).is_ok() {
                    protection = want;
                }

                // And fit inside what the servers allow. A server enforces its
                // bandwidth limit by dropping voice packets and saying nothing
                // — see `bandwidth` — so this is not a quality preference but
                // the difference between being heard and not.
                let want_bps = shared.bitrate_budget().bitrate_bps;
                if want_bps != bitrate && encoder.set_bitrate_bps(want_bps).is_ok() {
                    bitrate = want_bps;
                    shared.note_encoder_bitrate(want_bps);
                    tracing::info!("encoder bitrate now {want_bps} bit/s");
                }
                if allowed {
                    if let Ok(packet) = encoder.encode(&frame[..FRAME_SAMPLES]) {
                        on_frame(sequence, packet, false);
                        sequence += SEQ_UNITS_PER_FRAME;
                        was_transmitting = true;
                    }
                } else if was_transmitting {
                    // Send one terminator so the far end closes the stream
                    // immediately instead of waiting for its jitter buffer to
                    // time out. Then silence ceases sending until the gate
                    // reopens (Opus DTX is not enabled; in Voice-activated
                    // mode this occurs once the 1000 ms VAD hangover closes).
                    // A const, not an allocation. This runs at the end of
                    // every phrase — dozens of times a minute on voice
                    // activation — and it was allocating a frame of silence
                    // on the audio thread to do it.
                    const SILENCE: [f32; FRAME_SAMPLES] = [0.0; FRAME_SAMPLES];
                    if let Ok(packet) = encoder.encode(&SILENCE) {
                        on_frame(sequence, packet, true);
                        sequence += SEQ_UNITS_PER_FRAME;
                    }
                    // The counter keeps climbing for the life of the session.
                    // Restarting it at zero puts every later burst *behind*
                    // the receiver's play head, and a jitter buffer discards
                    // what is behind its play head as arriving too late — so
                    // the opening of every utterance after the first is thrown
                    // away, and more of it the longer the session runs.
                    was_transmitting = false;
                }
                frame.clear();
            }
            timings.record(Stage::Encode, lap.split());

            // The span, against the sum of the splits above. What the two
            // disagree by is time nothing here is holding a stopwatch on —
            // which on a busy phone is most of the story, and is the difference
            // between a stage that is slow and a worker that is being starved.
            let block_us = block_started.elapsed().as_micros().min(u32::MAX as u128) as u32;
            timings.block(block_us, backlog_ms);
            shared.publish_stage_timings(timings);

            // The one place that decides what to give up, and it decides from
            // the whole block rather than from any stage's own stopwatch. See
            // `audio::relief` for the order and the measurements behind it.
            //
            // Two conditions, one ladder. The block deadline is the primary
            // one and answers within a second; the CPU is a slower backstop
            // for a phone that is saturated without any single block being
            // late — see `relief::note_cpu`. Whichever fires, the same rung
            // goes, so a device failing both does not skip any.
            let mut stepped = relief.note_block(block_us, echo_us);
            if stepped.is_none() {
                let since = cpu_sampled_at.elapsed();
                if since.as_secs_f32() >= 1.0 {
                    cpu_sampled_at = std::time::Instant::now();
                    let (cpu_percent, _) = crate::usage::process_usage();
                    stepped = relief.note_cpu(cpu_percent, since.as_secs_f32());
                }
            }
            // Below the bottom of the ladder there is one thing left to give,
            // and it is not a rung — see `relief::AecCut`. Applied here rather
            // than beside the rung because the filter length is read every
            // block from `relief.aec_taps()` a few hundred lines up; this only
            // has to say it happened.
            if let Some(relief::Step::Aec(cut)) = stepped {
                tracing::warn!(
                    "the chain is still over {} ms with nothing left to give up, \
                     and the echo canceller is why: shortening its filter to {:?}",
                    relief::BUDGET_US / 1000,
                    cut,
                );
            }
            if let Some(relief::Step::Rung(rung)) = stepped {
                // Into the process-wide floor, so this survives the worker.
                // The worker is per device-open, which is per call — without
                // this, everything a hard conversation taught the ladder was
                // forgotten the moment the devices closed, and the next call
                // spent another six seconds learning it again.
                super::probe::record_rung(rung);
                tracing::warn!(
                    "the capture chain could not return a block inside {} ms; \
                     giving up {rung:?} for this session",
                    relief::BUDGET_US / 1000
                );
                processor.set_relief(rung.skip_pitch(), rung.skip_rnnoise());
                onset_delay.set_enabled(!rung.skip_paydown());
                if rung.simple_model() {
                    // Rebuilds the graph, so it stalls this block — see
                    // `Enhancer::use_simple_model`. At most once a session, and
                    // only on a device that has already given up everything
                    // above it, where the alternative on offer is no enhancer.
                    enhancer.use_simple_model();
                }
                while enhancer.effort().index() < rung.enhancer_rungs() {
                    enhancer.step_down();
                }
            }

            // The setting, which is not the ladder and does not move with it:
            // it chooses the model and leaves every other stage alone. Read
            // every block because a rider can change it mid-call; it is one
            // relaxed load, and the rebuild behind it only happens when the
            // answer differs from what is loaded.
            //
            // Guarded by the rung rather than written as its `else`, because a
            // device that walked all the way down to `SimpleModel` on its own
            // must stay there whatever the setting says. The ladder does not
            // climb, and a setting must not climb it on the ladder's behalf.
            //
            // `simple_model_wanted` and not `force_simple_model`: on a
            // single-core device the cheap model is a floor rather than a
            // preference, and reading the preference here would swap the
            // expensive one back in a block after it was chosen.
            if !relief.level().simple_model() {
                enhancer.set_simple_model(super::deepfilter::simple_model_wanted());
            }
        }

        // Cues are not drained here. The output callback mixes them over the
        // voice as it plays, which is the only way a cue sounds *over* speech
        // rather than pushing it later.

        // --- playback path ------------------------------------------------
        let need_more = shared.playback_queue.lock().len() < FRAME_SAMPLES * 3;
        if need_more {
            mix_speakers(&shared, &mut mix_scratch, &mut mixed);
            did_work |= !mixed.is_empty();
        }

        if !did_work {
            // Nothing to do. Woken by whoever produces the next block rather
            // than by a timer, so an idle engine costs no wakeups at all.
            //
            // The deadline is a backstop against a signal this has not thought
            // of, and is well under one block so that even then nothing falls
            // behind. It is not what the loop runs on.
            shared.await_work(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::codec::{Quality, VoiceEncoder};

    #[test]
    fn audio_captured_under_mute_never_reaches_the_output() {
        const BLOCK: usize = 480;
        const BEFORE: f32 = 0.1;
        const DURING: f32 = 0.2;
        const AFTER: f32 = 0.3;
        let mut delay = Paydown::new();
        let mut sent_before = false;
        // Talk long enough to prime the line and send.
        for _ in 0..60 {
            let mut b = vec![BEFORE; BLOCK];
            if !delay_for_transmit(&mut delay, &mut b, false) {
                sent_before = true;
            }
        }
        assert!(sent_before, "the line never primed");
        // Muted: whatever comes out is not sent, and nothing goes in.
        for _ in 0..30 {
            let mut b = vec![DURING; BLOCK];
            assert!(!delay_for_transmit(&mut delay, &mut b, true));
        }
        assert!(delay.is_empty(), "muted audio was kept in the look-ahead");
        // Unmuted and talking: only post-unmute audio may come out.
        let mut emitted = 0usize;
        for _ in 0..60 {
            let mut b = vec![AFTER; BLOCK];
            if !delay_for_transmit(&mut delay, &mut b, false) {
                assert!(
                    b.iter().all(|s| (*s - AFTER).abs() < 1e-6),
                    "audio from before unmute was emitted after it"
                );
                emitted += 1;
            }
        }
        assert!(emitted > 0, "nothing was sent after unmute");
    }

    fn encoded_frames(n: usize) -> Vec<Vec<u8>> {
        let mut enc = VoiceEncoder::new(Quality::Balanced).unwrap();
        (0..n)
            .map(|i| {
                let pcm: Vec<f32> = (0..FRAME_SAMPLES)
                    .map(|s| {
                        let t = (i * FRAME_SAMPLES + s) as f32 / 48000.0;
                        (2.0 * std::f32::consts::PI * 300.0 * t).sin() * 0.5
                    })
                    .collect();
                enc.encode(&pcm).unwrap()
            })
            .collect()
    }

    #[test]
    fn the_chosen_quality_survives_the_budget_poll() {
        // The worker sets the encoder to whatever `bitrate_budget` says on
        // every block. When that ignored the configured quality, High and Low
        // were overwritten with Balanced on the first block.
        for q in [Quality::Low, Quality::Balanced, Quality::High] {
            let shared = AudioShared::new();
            shared.set_quality(q);
            let b = shared.bitrate_budget();
            assert_eq!(b.bitrate_bps, q.bitrate() as u32, "{q:?} with no cap");
            assert!(!b.capped);
            assert_eq!(shared.encoder_bitrate_bps(), q.bitrate() as u32);
        }
    }

    #[test]
    fn opting_into_auto_on_tcp_uses_the_ceiling_without_changing_fixed() {
        let shared = AudioShared::new();
        shared.set_bitrate_mode(BitrateMode::fixed(48_000));
        let tcp = LinkReport {
            tunnelled: true,
            ..LinkReport::default()
        };
        assert_eq!(shared.report_link(tcp), 48_000);
        assert_eq!(shared.preferred_bitrate_bps(), 48_000);
        shared.set_bitrate_mode(BitrateMode::Auto);
        assert_eq!(shared.preferred_bitrate_bps(), 24_000);
        assert_eq!(shared.report_link(LinkReport::default()), 32_000);
    }

    #[test]
    fn a_fixed_choice_is_never_overwritten_by_an_auto_update_in_flight() {
        let lossy = LinkReport {
            loss_up: Some(0.2),
            ..Default::default()
        };
        for _ in 0..50 {
            let shared = std::sync::Arc::new(AudioShared::new());
            shared.set_bitrate_mode(BitrateMode::Auto);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let auto = {
                let shared = shared.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..200 {
                        shared.report_link(lossy);
                    }
                })
            };
            barrier.wait();
            shared.set_bitrate_mode(BitrateMode::Fixed(48_000));
            auto.join().unwrap();
            assert_eq!(shared.preferred_bitrate_bps(), 48_000);
        }
    }

    #[test]
    fn auto_follows_the_link_and_fixed_ignores_it() {
        let lossy = LinkReport {
            loss_up: Some(0.2),
            ..Default::default()
        };
        let shared = AudioShared::new();
        shared.set_bitrate_mode(BitrateMode::Auto);
        assert_eq!(
            shared.bitrate_budget().bitrate_bps,
            super::super::adaptive::AUTO_START_BPS
        );
        let after = shared.report_link(lossy);
        assert!(after < super::super::adaptive::AUTO_START_BPS);
        assert_eq!(shared.bitrate_budget().bitrate_bps, after);
        assert_eq!(shared.encoder_bitrate_bps(), after);

        shared.set_bitrate_mode(BitrateMode::Fixed(48_000));
        assert_eq!(shared.report_link(lossy), 48_000);
        assert_eq!(shared.bitrate_budget().bitrate_bps, 48_000);
        // Back to Auto resumes where the link left it, not from the start.
        shared.set_bitrate_mode(BitrateMode::Auto);
        assert_eq!(shared.bitrate_budget().bitrate_bps, after);
    }

    #[test]
    fn shared_starts_in_auto_at_auto_start_bps() {
        let shared = AudioShared::new();
        assert_eq!(shared.bitrate_mode(), BitrateMode::Auto);
        assert_eq!(
            shared.bitrate_budget().bitrate_bps,
            super::super::adaptive::AUTO_START_BPS
        );
        assert_eq!(
            shared.encoder_bitrate_bps(),
            super::super::adaptive::AUTO_START_BPS
        );
    }

    #[test]
    fn a_server_cap_still_wins_over_auto() {
        let shared = AudioShared::new();
        shared.set_bitrate_mode(BitrateMode::Fixed(64_000));
        shared.set_bandwidth_cap(72_000);
        // (72 000 − 12 800) × 0.9 = 53 280.
        let b = shared.bitrate_budget();
        assert!(b.capped);
        assert_eq!(b.bitrate_bps, 53_280);
    }

    #[test]
    fn a_server_cap_still_wins_over_the_chosen_quality() {
        let shared = AudioShared::new();
        shared.set_quality(Quality::High);
        // 32 kbit/s leaves (32 000 − 12 800) × 0.9 ≈ 17 kbit/s for audio.
        shared.set_bandwidth_cap(32_000);
        let b = shared.bitrate_budget();
        assert!(b.capped);
        assert!(b.bitrate_bps < Quality::High.bitrate() as u32);
        // And a cap looser than the choice does not raise it.
        shared.set_bandwidth_cap(128_000);
        let b = shared.bitrate_budget();
        assert!(!b.capped);
        assert_eq!(b.bitrate_bps, Quality::High.bitrate() as u32);
    }

    #[test]
    fn nothing_is_recorded_until_a_rider_asks_for_it() {
        // The default matters more than the feature: this writes a microphone
        // to storage, and it must be impossible to reach that state by
        // omission. A fresh engine records nothing and names no directory.
        let shared = AudioShared::new();
        assert!(!shared.is_diagnostic_recording());
        assert_eq!(
            shared.diagnostic_recording_state(),
            RecordingState::default()
        );

        // And a block handed over while off must not open anything, which is
        // the failure that would otherwise only show up as a file appearing on
        // a rider's phone.
        shared.record_block(Recorded {
            samples: vec![0.1; FRAME_SIZE],
            transmitting: true,
            speaking: true,
            gate_open: true,
            vad: 0.9,
            snr_db: 10.0,
            level_db: -20.0,
            floor_db: -40.0,
            harmonicity: 0.8,
            modulation: 0.5,
            ..Default::default()
        });
        assert!(!shared.is_diagnostic_recording());
    }

    #[test]
    fn a_session_writes_what_it_was_given_and_closes_when_stopped() {
        let dir = std::env::temp_dir().join(format!("mw-engine-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = AudioShared::new();
        shared.start_diagnostic_recording(&dir, "ride").unwrap();
        assert!(shared.is_diagnostic_recording());
        let state = shared.diagnostic_recording_state();
        assert!(state.active);
        assert!(
            !state.directory.is_empty(),
            "the rider has to be able to find the files"
        );

        for i in 0..5 {
            shared.record_block(Recorded {
                samples: vec![0.25; FRAME_SIZE],
                transmitting: i % 2 == 0,
                speaking: i % 2 == 0,
                gate_open: i % 2 == 0,
                vad: 0.7,
                snr_db: 9.0,
                level_db: -25.0,
                floor_db: -45.0,
                harmonicity: 0.6,
                modulation: 0.4,
                ..Default::default()
            });
        }

        // Stopping has to flush and close, not merely stop appending: the next
        // thing that happens is a rider sharing the file, and a file still
        // held open by a writer thread shares as a truncated one.
        shared.stop_diagnostic_recording();
        assert!(!shared.is_diagnostic_recording());

        let pcm = std::fs::read(dir.join("ride-000.s16")).unwrap();
        assert_eq!(pcm.len(), 5 * FRAME_SIZE * 2);
        let log = std::fs::read_to_string(dir.join("ride-000.csv")).unwrap();
        let rows = log.lines().filter(|l| !l.starts_with('#')).count();
        assert_eq!(rows, 6, "a header and one line per block");

        // Stopping twice is what happens when the interface and a teardown
        // path both do the tidy-up, and it must not panic.
        shared.stop_diagnostic_recording();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn protection_does_not_follow_the_loss_any_more() {
        // **This replaces two tests that asserted the opposite**, and they were
        // right about the code at the time: protection climbed with measured
        // loss between a floor of 5 and a ceiling of 40.
        //
        // Both would still pass today without testing anything, because the
        // floor and the ceiling are now the same number. A test that cannot
        // fail is worse than no test, so this asserts what is actually true:
        // the encoder is asked for everything, whatever the link is doing.
        //
        // Why is in `MIN_PROTECTION_PCT`. Briefly: the ladder was measured to
        // cost the same at every rung, so there was nothing to ration.
        let shared = AudioShared::new();
        assert_eq!(shared.protection_percent(), 100, "clean link");

        let mut invented = 0u64;
        let mut decoded = LOSS_WINDOW_FRAMES;
        for _ in 0..10 {
            invented += LOSS_WINDOW_FRAMES / 3;
            decoded += LOSS_WINDOW_FRAMES * 2 / 3;
            shared.note_inbound_loss(invented, decoded);
        }
        assert_eq!(shared.protection_percent(), 100, "a third of frames lost");

        for _ in 0..20 {
            invented += LOSS_WINDOW_FRAMES;
            shared.note_inbound_loss(invented, decoded);
        }
        assert_eq!(shared.protection_percent(), 100, "losing nearly everything");

        // The estimate underneath still moves, and is still worth having: it
        // is what a future ceiling would read, and what the diagnostics panel
        // would show if it grew a row for it.
        assert!(
            shared.inbound_loss_percent() > 20,
            "the loss estimate stopped tracking, so a ceiling could not return"
        );
    }

    #[test]
    fn a_single_frame_does_not_move_the_estimate() {
        // One frame either arrived or it did not, so measured alone it reads
        // as 0% or 100% loss. The mixer hands out one frame per round, so
        // without a window the encoder would be reconfigured on a coin flip
        // fifty times a second.
        let shared = AudioShared::new();
        for i in 1..LOSS_WINDOW_FRAMES {
            shared.note_inbound_loss(i, 0);
            assert_eq!(
                shared.inbound_loss_percent(),
                0,
                "the estimate moved after only {i} frames"
            );
        }
    }

    #[test]
    fn a_reconnect_does_not_read_as_a_perfect_link() {
        // discard_in_flight drops the speakers, and their counters with them.
        // A mark left over from the old ones makes the next window's deltas
        // saturate to zero, which reads as a link that suddenly stopped losing
        // anything at the exact moment it was re-established.
        let shared = AudioShared::new();
        let mut invented = 0u64;
        let mut decoded = 0u64;
        for _ in 0..10 {
            invented += LOSS_WINDOW_FRAMES / 2;
            decoded += LOSS_WINDOW_FRAMES / 2;
            shared.note_inbound_loss(invented, decoded);
        }
        assert!(shared.inbound_loss_percent() > 20);

        shared.discard_in_flight();
        assert_eq!(shared.inbound_loss_percent(), 0);
        // And the very next window is measured against zero, not against the
        // totals from before the reconnect.
        shared.note_inbound_loss(LOSS_WINDOW_FRAMES / 2, LOSS_WINDOW_FRAMES / 2);
        assert!(
            shared.inbound_loss_percent() > 0,
            "the first window after a reconnect was swallowed"
        );
    }

    #[test]
    fn the_look_ahead_hands_back_audio_from_before_the_decision() {
        // The mechanism, stated as arithmetic: sample n out is sample
        // n - ONSET_LOOKAHEAD_SAMPLES in. Everything else this does rests on
        // that being exactly true, off by not even one sample — an off-by-one
        // here would be inaudible and would quietly halve the protection.
        let mut delay = OnsetDelay::new();
        let mut produced: Vec<f32> = Vec::new();
        let total = ONSET_LOOKAHEAD_SAMPLES * 3;
        let source: Vec<f32> = (0..total).map(|i| i as f32).collect();

        for chunk in source.chunks(FRAME_SIZE) {
            let mut block = chunk.to_vec();
            if delay.shift(&mut block) {
                produced.extend_from_slice(&block);
            }
        }

        assert!(!produced.is_empty(), "nothing came out at all");
        for (i, s) in produced.iter().enumerate() {
            assert_eq!(*s, i as f32, "sample {i} was not delayed by the look-ahead");
        }
        // And what it held back is the delay itself, not a rounding of it.
        assert_eq!(
            total - produced.len(),
            ONSET_LOOKAHEAD_SAMPLES,
            "held back the wrong amount"
        );
    }

    #[test]
    fn a_quiet_onset_survives_a_detector_that_only_hears_the_vowel() {
        // The fault, reproduced. A word starting on "s" or "f" leads with
        // 60 ms of quiet turbulence before the vowel arrives, and no detector
        // can decide that turbulence is speech until it has heard it — by
        // which time, without a delay, it has been discarded and the far end
        // hears "ixty" for "sixty".
        //
        // Modelled with the smallest thing that shows it: a quiet lead-in, a
        // loud body, and a detector that fires only on the loud part.
        const LEAD: usize = FRAME_SIZE * 6; // 60 ms of leading consonant
        let mut source = vec![0.0f32; FRAME_SIZE * 4]; // silence first
        source.extend(std::iter::repeat_n(0.05f32, LEAD)); // the "s"
        source.extend(std::iter::repeat_n(0.8f32, FRAME_SIZE * 20)); // the vowel

        let mut delay = OnsetDelay::new();
        let mut sent: Vec<f32> = Vec::new();
        for chunk in source.chunks(FRAME_SIZE) {
            // The decision is made on the block as captured, before the delay.
            let loud = crate::audio::dsp::rms(chunk) > 0.5;
            let mut block = chunk.to_vec();
            if !delay.shift(&mut block) {
                continue;
            }
            if loud {
                sent.extend_from_slice(&block);
            }
        }

        // Everything sent while the detector was firing, and the leading
        // consonant has to be in there: 80 ms of look-ahead against 60 ms of
        // lead-in means all of it, plus a little of the silence before.
        let quiet_lead = sent.iter().filter(|s| (**s - 0.05).abs() < 1e-6).count();
        assert!(
            quiet_lead >= LEAD,
            "only {quiet_lead} of {LEAD} samples of the leading consonant were sent"
        );
    }

    #[test]
    fn the_tail_after_a_sentence_is_200_ms_at_every_delay_the_paydown_reaches() {
        // Constants that only mean anything together, which is the whole reason
        // for asserting them. The envelope runs on audio the delay line has
        // already held back, so what a listener hears after the detector drops
        // is the hold and fade *minus* that delay.
        //
        // **The delay is no longer one number**, so neither is the check: the
        // pay-down drains from `LOOKAHEAD_MS` to `FLOOR_MS` during a phrase and
        // the ladder can pin it at `FALLBACK_MS`. The tail has to come out at
        // 200 ms at every one of them, or a rider gets a different amount of
        // their last consonant depending on how far into the sentence they
        // were. This is the only warning there would be.
        use super::super::paydown;
        let ms = |n: usize| n * 1000 / SAMPLE_RATE as usize;
        for held_ms in [
            paydown::FLOOR_MS,
            paydown::FALLBACK_MS,
            paydown::LOOKAHEAD_MS,
        ] {
            let held = SAMPLE_RATE as usize * held_ms / 1000;
            // Exactly the expression the worker uses at an opening.
            let hold = VAD_TAIL_SAMPLES + held.saturating_sub(VAD_FADE_SAMPLES);
            let delivered = hold + VAD_FADE_SAMPLES - held;
            assert_eq!(
                ms(delivered),
                VAD_TAIL_MS,
                "audio sent after the detector drops, at {held_ms} ms of delay"
            );
        }
        assert_eq!(ms(VAD_FADE_SAMPLES), 30, "linear fade at the very end");
    }

    #[test]
    fn nothing_is_sent_while_the_look_ahead_is_still_filling() {
        // Passing the current block through while the ring fills would defeat
        // the delay on exactly the first word after voice activation is
        // chosen, which is the one a rider is listening for when they test it.
        let mut delay = OnsetDelay::new();
        let mut block = vec![0.5f32; FRAME_SIZE];
        let blocks_to_fill = ONSET_LOOKAHEAD_SAMPLES / FRAME_SIZE;
        for i in 0..blocks_to_fill {
            assert!(
                !delay.shift(&mut block),
                "block {i} should still be filling"
            );
        }
        assert!(delay.shift(&mut block), "should be running by now");
    }

    #[test]
    fn a_deep_backlog_reaches_the_listener_faster_than_real_time() {
        // The unit tests around SpeakerBuffer prove it hands out shorter
        // frames when it is holding too much. That is only half the claim, and
        // the other half lives here: nothing anywhere sets a playback *rate*.
        // The mixer is paced by how empty the playback queue is, and the queue
        // is drained by the output device at the speed of the world — so
        // producing fewer samples from the same packet is the entire mechanism
        // by which a backlog is caught up. If that link were ever broken the
        // buffer would still shorten its frames and the listener would still
        // be four seconds behind, with every unit test passing.
        let shared = AudioShared::new();
        // Four seconds arriving at once, as it does at the far side of a
        // tunnel. Numbered in tens of milliseconds, which is Mumble's unit.
        for (i, f) in encoded_frames(200).into_iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64 * 2, f, false));
        }

        let (mut scratch, mut mixed) = (Vec::new(), Vec::new());
        let rounds = 100usize;
        for _ in 0..rounds {
            // The worker keeps mixing while the queue is short.
            for _ in 0..16 {
                if shared.playback_queue.lock().len() >= FRAME_SAMPLES * 3 {
                    break;
                }
                mix_speakers(&shared, &mut scratch, &mut mixed);
                if mixed.is_empty() {
                    break;
                }
            }
            // And the device takes one period, whatever is there.
            let mut q = shared.playback_queue.lock();
            for _ in 0..FRAME_SAMPLES {
                if q.pop_front().is_none() {
                    break;
                }
            }
        }

        let (invented, decoded) = shared
            .speakers
            .lock()
            .values()
            .map(|b| b.frame_counts())
            .fold((0u64, 0u64), |(a, c), (x, y)| (a + x, c + y));
        assert_eq!(invented, 0, "a complete stream should invent nothing");
        assert!(
            decoded as f32 > rounds as f32 * 1.3,
            "{rounds} periods of real time played only {decoded} frames of a backlog"
        );
    }

    fn packet(session: u32, seq: u64, opus: Vec<u8>, term: bool) -> VoicePacket {
        VoicePacket {
            session: Some(session),
            target: 0,
            sequence: seq,
            opus,
            terminator: term,
            position: None,
        }
    }

    #[test]
    fn the_chain_status_is_free_to_ask_for_and_starts_out_untrusted() {
        // Unlike the spectrum, this costs nothing and is always current, so
        // reading it must never arm anything.
        let shared = AudioShared::new();
        let before = shared.chain_status();

        // Nothing has been processed, so it must say so rather than claim a
        // confident "not speaking" that a reader would draw as a red dot.
        assert!(before.warming_up);
        assert!(!before.transmitting);
        assert!(
            !shared.spectrum_wanted(0),
            "asking for the chain status armed the analyser"
        );

        let published = ChainStatus {
            warming_up: false,
            would_pass_voice_activated: true,
            transmitting: false,
            level_db: -22.0,
            ..ChainStatus::default()
        };
        shared.publish_chain_status(published);

        let got = shared.chain_status();
        // The case worth being able to see: voice activation would have opened,
        // and the rider still was not transmitted — so the mode is what stopped
        // them, not the noise.
        assert!(got.would_pass_voice_activated);
        assert!(!got.transmitting);
        assert!(!got.warming_up);
        assert_eq!(got, published);
    }

    #[test]
    fn asking_for_a_spectrum_arms_it_and_not_asking_disarms_it() {
        // The whole design of this feature. The diagnostics panel is never
        // disposed — it is only slid off screen — so there is no reliable
        // moment at which to switch the analyser off. It is armed by being
        // asked, and lapses on its own.
        let shared = AudioShared::new();

        // Nobody has asked: the worker must not do the work.
        assert!(!shared.spectrum_wanted(0));

        shared.take_spectrum();
        assert!(shared.spectrum_wanted(0), "asking did not arm it");
        assert!(
            shared.spectrum_wanted(AudioShared::SPECTRUM_ARM_BLOCKS - 1),
            "it lapsed before the half second was up"
        );
        assert!(
            !shared.spectrum_wanted(AudioShared::SPECTRUM_ARM_BLOCKS),
            "it did not lapse — a caller that stops asking would be paid for ever"
        );
    }

    #[test]
    fn the_arming_window_moves_with_the_blocks_already_processed() {
        // Arming is relative to now, not to zero. Getting this wrong would give
        // a long-running session an ask that had already expired before it was
        // made, and the panel would show nothing with no way to tell why.
        let shared = AudioShared::new();
        for _ in 0..1_000 {
            shared.next_block_index();
        }
        let now = shared.next_block_index() + 1;

        shared.take_spectrum();
        assert!(shared.spectrum_wanted(now));
        assert!(!shared.spectrum_wanted(now + AudioShared::SPECTRUM_ARM_BLOCKS));
    }

    #[test]
    fn the_classifier_window_arms_and_lapses_the_same_way() {
        // Same argument as the spectrum, and a stronger one: this feeds a
        // neural network, so a tap left collecting for a caller that stopped
        // asking is battery spent on a model nobody is running.
        let shared = AudioShared::new();
        assert!(!shared.waveform_wanted(0));

        shared.take_waveform();
        assert!(shared.waveform_wanted(0), "asking did not arm it");
        assert!(
            shared.waveform_wanted(AudioShared::WAVEFORM_ARM_BLOCKS - 1),
            "it lapsed before the five seconds were up"
        );
        assert!(
            !shared.waveform_wanted(AudioShared::WAVEFORM_ARM_BLOCKS),
            "it did not lapse"
        );
    }

    #[test]
    fn a_window_is_only_handed_out_once() {
        // Taken rather than copied: two readers polling would otherwise both
        // classify the same second of audio, and the second verdict would look
        // like confirmation of the first while being the same measurement.
        let shared = AudioShared::new();
        assert!(shared.take_waveform().is_none());

        shared.publish_waveform(Box::new(crate::audio::waveform::WaveformFrame {
            samples: [0.0; crate::audio::waveform::WINDOW],
            seq: 1,
        }));
        assert!(shared.take_waveform().is_some());
        assert!(
            shared.take_waveform().is_none(),
            "the window was handed out twice"
        );
    }

    #[test]
    fn block_indices_are_handed_out_once_each() {
        let shared = AudioShared::new();
        let a = shared.next_block_index();
        let b = shared.next_block_index();
        let c = shared.next_block_index();
        assert_eq!((a, b, c), (0, 1, 2));
    }

    #[test]
    fn a_published_frame_is_what_comes_back() {
        let shared = AudioShared::new();
        assert!(
            shared.take_spectrum().is_none(),
            "a frame appeared from nowhere"
        );

        let frame = SpectrumFrame {
            seq: 42,
            harmonicity: 0.75,
            ..SpectrumFrame::default()
        };
        shared.publish_spectrum(frame);

        let got = shared.take_spectrum().expect("nothing published");
        assert_eq!(got.seq, 42);
        assert!((got.harmonicity - 0.75).abs() < 1e-6);
    }

    #[test]
    fn mixes_a_single_speaker_into_the_playback_queue() {
        let shared = AudioShared::new();
        // Enough to clear the target backlog, counted off it rather than
        // written out: the default is a tuning decision and this test is about
        // mixing, not about its value.
        for (i, f) in encoded_frames(DEFAULT_TARGET_FRAMES + 1)
            .into_iter()
            .enumerate()
        {
            shared.push_incoming(0, &packet(1, i as u64, f, false));
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        mix_speakers(&shared, &mut a, &mut b);

        let q = shared.playback_queue.lock();
        assert_eq!(q.len(), FRAME_SAMPLES, "one frame should have been mixed");
        assert!(q.iter().any(|s| s.abs() > 0.01), "mixed audio was silent");
    }

    #[test]
    fn mixes_two_speakers_without_clipping() {
        let shared = AudioShared::new();
        let frames = encoded_frames(DEFAULT_TARGET_FRAMES + 1);
        for (i, f) in frames.iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64, f.clone(), false));
            shared.push_incoming(0, &packet(2, i as u64, f.clone(), false));
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        mix_speakers(&shared, &mut a, &mut b);

        let q = shared.playback_queue.lock();
        assert!(q.iter().all(|s| s.abs() <= 1.0), "mix clipped");
        assert!(q.iter().any(|s| s.abs() > 0.01), "mix was silent");
    }

    #[test]
    fn deafened_drops_incoming_audio() {
        let shared = AudioShared::new();
        shared.set_deafened(true);
        for (i, f) in encoded_frames(6).into_iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64, f, false));
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        mix_speakers(&shared, &mut a, &mut b);
        assert!(
            shared.playback_queue.lock().is_empty(),
            "deafened must not queue audio"
        );
    }

    #[test]
    fn finished_speakers_are_reaped() {
        let shared = AudioShared::new();
        let frames = encoded_frames(2);
        // Numbered in 10 ms units, as a conforming sender of 20 ms frames does.
        shared.push_incoming(0, &packet(7, 0, frames[0].clone(), false));
        shared.push_incoming(0, &packet(7, SEQ_UNITS_PER_FRAME, frames[1].clone(), true));

        let (mut a, mut b) = (Vec::new(), Vec::new());
        for _ in 0..6 {
            mix_speakers(&shared, &mut a, &mut b);
        }
        assert!(
            shared.speakers.lock().is_empty(),
            "a finished speaker should be dropped"
        );
    }

    #[test]
    fn playback_queue_is_bounded() {
        let shared = AudioShared::new();
        let frames = encoded_frames(1);
        // Push far more audio than could ever be consumed.
        for i in 0..5000u64 {
            shared.push_incoming(0, &packet(1, i, frames[0].clone(), false));
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for _ in 0..500 {
            mix_speakers(&shared, &mut a, &mut b);
        }
        assert!(
            shared.playback_queue.lock().len() <= MAX_QUEUED_OUTPUT_SAMPLES,
            "playback queue grew unbounded"
        );
    }

    #[test]
    fn level_meter_roundtrips_through_the_atomic() {
        let shared = AudioShared::new();
        for db in [-90.0f32, -60.0, -20.0, -3.0, 0.0] {
            shared.store_level(db);
            assert!(
                (shared.input_level_db() - db).abs() < 0.05,
                "level {db} came back as {}",
                shared.input_level_db()
            );
        }
    }

    #[test]
    fn noise_floor_and_threshold_are_reported_separately() {
        // The meters draw both, and the gap between them is the margin being
        // tuned. Sharing one atomic would collapse that gap to zero and make a
        // rising noise floor invisible.
        let shared = AudioShared::new();
        shared.store_noise_floor(-52.0);
        shared.store_threshold(-43.0);

        assert!((shared.noise_floor_db() - -52.0).abs() < 0.05);
        assert!((shared.activation_threshold_db() - -43.0).abs() < 0.05);

        // And the floor can move without dragging the threshold with it.
        shared.store_noise_floor(-31.0);
        assert!((shared.noise_floor_db() - -31.0).abs() < 0.05);
        assert!((shared.activation_threshold_db() - -43.0).abs() < 0.05);
    }

    #[test]
    fn mute_and_deafen_flags_are_independent() {
        let shared = AudioShared::new();
        assert!(!shared.is_muted() && !shared.is_deafened());
        shared.set_muted(true);
        assert!(shared.is_muted() && !shared.is_deafened());
        shared.set_deafened(true);
        assert!(shared.is_muted() && shared.is_deafened());
        shared.set_muted(false);
        assert!(!shared.is_muted() && shared.is_deafened());
    }

    #[test]
    fn packets_without_a_session_are_ignored() {
        let shared = AudioShared::new();
        let mut p = packet(1, 0, encoded_frames(1)[0].clone(), false);
        p.session = None;
        shared.push_incoming(0, &p);
        assert!(shared.speakers.lock().is_empty());
    }

    #[test]
    fn identical_session_ids_on_two_servers_stay_separate() {
        // The dual-server case: both servers happen to assign session id 1 to
        // different people. Their audio must not land in the same jitter buffer,
        // or the two streams would interleave into garbage.
        let shared = AudioShared::new();
        let frames = encoded_frames(4);
        for (i, f) in frames.iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64, f.clone(), false));
            shared.push_incoming(1, &packet(1, i as u64, f.clone(), false));
        }
        assert_eq!(
            shared.speakers.lock().len(),
            2,
            "same session id on different servers must produce two speakers"
        );
    }

    #[test]
    fn gains_clamp_to_their_supported_range() {
        let s = AudioShared::new();
        assert_eq!(s.input_gain_db(), 0.0, "starts at unity");

        s.set_input_gain_db(12.5);
        assert!((s.input_gain_db() - 12.5).abs() < 0.02);

        // Beyond the range it must clamp, not wrap or distort wildly.
        s.set_input_gain_db(1000.0);
        assert_eq!(s.input_gain_db(), MAX_INPUT_GAIN_DB);
        s.set_input_gain_db(-1000.0);
        assert_eq!(s.input_gain_db(), MIN_INPUT_GAIN_DB);

        s.set_output_volume_db(-6.0);
        assert!((s.output_volume_db() + 6.0).abs() < 0.02);
        s.set_output_volume_db(999.0);
        assert_eq!(s.output_volume_db(), MAX_OUTPUT_VOLUME_DB);
        s.set_output_volume_db(-999.0);
        assert_eq!(s.output_volume_db(), MIN_OUTPUT_VOLUME_DB);
    }

    #[test]
    fn output_level_meter_roundtrips() {
        let s = AudioShared::new();
        for db in [-80.0f32, -24.0, -1.0] {
            s.store_output_level(db);
            assert!((s.output_level_db() - db).abs() < 0.05);
        }
    }

    #[test]
    fn disabling_monitor_flushes_pending_playback() {
        // Otherwise a burst of your own voice keeps playing after you switch
        // monitoring off.
        let s = AudioShared::new();
        s.set_monitor(true);
        assert!(s.is_monitoring());
        s.monitor_queue
            .lock()
            .extend(std::iter::repeat_n(0.4, 4800));

        s.set_monitor(false);
        assert!(!s.is_monitoring());
        assert!(s.monitor_queue.lock().is_empty());
    }

    #[test]
    fn arrival_and_departure_cues_are_short_quiet_and_mirrored() {
        // These fire whenever anyone comes or goes, so on a busy channel they
        // are heard constantly. Anything with the weight of a disconnection
        // tone would wear out within a ride.
        let join = render_cue(AudioCue::ParticipantJoined);
        let leave = render_cue(AudioCue::ParticipantLeft);
        let drop = render_cue(AudioCue::Disconnected);

        for pcm in [&join, &leave] {
            let millis = pcm.len() * 1000 / SAMPLE_RATE as usize;
            assert!(millis <= 200, "cue runs for {millis} ms");
            assert!(
                super::super::dsp::peak(pcm) < super::super::dsp::peak(&drop),
                "an arrival should not be as loud as losing the connection"
            );
        }

        // Rising for an arrival and falling for a departure, the same grammar
        // the connection cues use, so neither has to be learned separately.
        let rises = |c: AudioCue| {
            let s = c.segments();
            s.first().unwrap().0 < s.last().unwrap().0
        };
        assert!(rises(AudioCue::ParticipantJoined));
        assert!(!rises(AudioCue::ParticipantLeft));
    }

    #[test]
    fn a_cue_sounds_over_speech_instead_of_displacing_it() {
        // The bug this guards against does not sound like a cue problem: the
        // cue plays fine, and the *speech* breaks up, seemingly at random and
        // seemingly because of the network. Queued behind the voice, every cue
        // adds its whole length to the backlog and never gives it back.
        let shared = AudioShared::new();
        shared
            .playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.2, 960));
        shared
            .cue_queue
            .lock()
            .extend(std::iter::repeat_n(0.5, 480));

        let mut out = Vec::new();
        fill_output_block(&shared, 480, &mut out);

        // The cue is heard on top of the speech in this very block...
        assert_eq!(out.len(), 480);
        assert!(
            out.iter().all(|s| (*s - 0.7).abs() < 1e-6),
            "cue did not mix"
        );

        // ...and the speech has advanced by exactly one block, not been pushed
        // 480 samples further into the future.
        assert_eq!(
            shared.playback_queue.lock().len(),
            480,
            "the cue displaced queued speech instead of mixing with it"
        );
        assert!(shared.cue_queue.lock().is_empty());
    }

    #[test]
    fn a_repeating_cue_does_not_grow_the_backlog() {
        // The dialing cue repeats for as long as a connection is being chased.
        // If each repeat added to the queue, latency would climb until the cap
        // started discarding audio.
        let shared = AudioShared::new();
        let mut out = Vec::new();
        for _ in 0..40 {
            shared
                .playback_queue
                .lock()
                .extend(std::iter::repeat_n(0.1, 480));
            shared
                .cue_queue
                .lock()
                .extend(std::iter::repeat_n(0.3, 480));
            fill_output_block(&shared, 480, &mut out);
        }
        assert!(
            shared.playback_queue.lock().len() <= 480,
            "backlog grew to {} samples",
            shared.playback_queue.lock().len()
        );
    }

    #[test]
    fn cues_are_referenced_because_they_really_are_played() {
        // Unlike the monitor, a cue leaves the speaker and echoes back, so the
        // canceller has to know about it.
        let shared = AudioShared::new();
        shared
            .cue_queue
            .lock()
            .extend(std::iter::repeat_n(0.4, 480));

        let mut out = Vec::new();
        fill_output_block(&shared, 480, &mut out);

        let echo = shared.echo_reference.lock();
        assert_eq!(echo.len(), 480);
        assert!(echo.iter().all(|s| (*s - 0.4).abs() < 1e-6));
    }

    /// The reference is a recording of the speaker, and a speaker that is
    /// silent is still a speaker.
    ///
    /// **This is the shape of the bug, not a style preference.** The reference
    /// used to be written only when a mixer produced something, so every pause
    /// between the far end's phrases was cut out of it while the microphone ran
    /// on continuously — a recording with the gaps spliced away, whose offset
    /// from real time changed at every gap. Build 123 measured 44% of blocks
    /// arriving at the canceller with nothing in them.
    ///
    /// Asserted as a *rate*, because that is what actually matters: over any
    /// stretch of playing, the reference has to grow by one sample per sample
    /// the device consumed, whether or not anybody was talking.
    #[test]
    fn the_reference_keeps_time_when_nothing_is_playing() {
        let shared = AudioShared::new();

        // Two blocks of real audio, then nothing, which is the ordinary shape
        // of a conversation.
        shared
            .playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.25, 960));

        let mut out = Vec::new();
        let mut referenced = 0u64;
        for _ in 0..2 {
            referenced += fill_output_block(&shared, 480, &mut out) as u64;
        }
        assert_eq!(referenced, 960, "real audio should record itself");

        // Now the queue is dry and the device plays silence anyway. Nothing is
        // pulled, so nothing records itself — and the caller has to say so.
        let empty = fill_output_block(&shared, 480, &mut out);
        assert_eq!(empty, 0, "there was nothing to pull");
        record_played_silence(&shared, 480);

        assert_eq!(
            shared.echo_reference.lock().len(),
            960 + 480,
            "the silence the speaker played is part of what it played"
        );

        // And it is silence rather than a gap: the last block has to be there
        // and has to be zero, or the canceller is being handed a splice.
        let echo = shared.echo_reference.lock();
        assert!(
            echo.iter().skip(960).all(|s| *s == 0.0),
            "the padding must be silence, not whatever was there before"
        );
        assert!(
            echo.iter().take(960).all(|s| (*s - 0.25).abs() < 1e-6),
            "and it must not disturb what came before it"
        );
    }

    /// A stall costs the oldest audio, not all of it.
    ///
    /// Clearing the queue outright threw away the samples the worker was about
    /// to ask for along with the stale ones, so one late block cost the
    /// canceller its whole reference and a second of re-convergence.
    #[test]
    fn an_overfull_reference_drops_the_oldest_and_keeps_the_newest() {
        let shared = AudioShared::new();
        shared
            .echo_reference
            .lock()
            .extend(std::iter::repeat_n(0.1, MAX_QUEUED_OUTPUT_SAMPLES));

        shared
            .playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.9, 480));
        let mut out = Vec::new();
        fill_output_block(&shared, 480, &mut out);

        let echo = shared.echo_reference.lock();
        assert_eq!(echo.len(), MAX_QUEUED_OUTPUT_SAMPLES, "the cap still holds");
        assert!(
            echo.iter().rev().take(480).all(|s| (*s - 0.9).abs() < 1e-6),
            "the newest audio — the part the worker is about to want — survived"
        );
    }

    #[test]
    fn monitored_audio_never_becomes_the_echo_reference() {
        // The bug this guards against is subtle and sounds like a hardware
        // fault: with monitoring referenced, the canceller is told the person
        // at the microphone is the echo, converges on removing them, and the
        // user hears a howl instead of themselves.
        let shared = AudioShared::new();
        shared.set_monitor(true);
        shared
            .monitor_queue
            .lock()
            .extend(std::iter::repeat_n(0.5, 480));

        let mut out = Vec::new();
        fill_output_block(&shared, 480, &mut out);

        assert_eq!(out.len(), 480, "monitoring must drive output on its own");
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6));
        assert!(
            shared.echo_reference.lock().is_empty(),
            "the near-end talker must never be handed back as the far end"
        );
    }

    #[test]
    fn remote_audio_is_referenced_and_monitoring_mixes_on_top() {
        let shared = AudioShared::new();
        shared
            .playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.25, 480));
        shared.set_monitor(true);
        shared
            .monitor_queue
            .lock()
            .extend(std::iter::repeat_n(0.5, 480));

        let mut out = Vec::new();
        fill_output_block(&shared, 480, &mut out);

        // Heard: both. Referenced: only what came from the far end.
        assert!(out.iter().all(|s| (*s - 0.75).abs() < 1e-6));
        let echo = shared.echo_reference.lock();
        assert_eq!(echo.len(), 480);
        assert!(echo.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn output_mixing_clamps_rather_than_wrapping() {
        let shared = AudioShared::new();
        shared
            .playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.9, 480));
        shared.set_monitor(true);
        shared
            .monitor_queue
            .lock()
            .extend(std::iter::repeat_n(0.9, 480));

        let mut out = Vec::new();
        fill_output_block(&shared, 480, &mut out);
        assert!(out.iter().all(|s| *s <= 1.0 && *s >= -1.0));
    }

    #[test]
    fn monitoring_does_not_leave_remote_audio_behind() {
        // Switching the microphone test off must not silence people who are
        // actually talking, so the two queues have to stay separate.
        let s = AudioShared::new();
        s.playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.3, 960));
        s.set_monitor(true);
        s.monitor_queue.lock().extend(std::iter::repeat_n(0.4, 960));

        s.set_monitor(false);
        assert!(s.monitor_queue.lock().is_empty());
        assert_eq!(
            s.playback_queue.lock().len(),
            960,
            "remote audio was dropped when monitoring stopped"
        );
    }

    #[test]
    fn test_tone_is_rendered_at_the_requested_length_and_can_be_cancelled() {
        let s = AudioShared::new();
        assert!(!s.test_tone_active());

        s.play_test_tone(500);
        assert!(s.test_tone_active());
        assert_eq!(
            s.cue_queue.lock().len(),
            SAMPLE_RATE as usize / 2,
            "500 ms at 48 kHz"
        );

        s.stop_test_tone();
        assert!(!s.test_tone_active());
    }

    /// Capture and connection are different facts and must not sound alike.
    ///
    /// **A rider reported hearing the connection cues when capture switched.**
    /// They were not: `CaptureLive` was a rising pair and so is `Reconnected`,
    /// a fifth apart, and two rising tones is two rising tones in a helmet at
    /// speed. The documented grammar — rising means restored — had been
    /// followed so faithfully by both that it stopped telling them apart.
    ///
    /// What separates them now is rhythm rather than pitch: the capture cues
    /// carry the three-bop countdown and the connection cues do not. Length is
    /// the cheap, robust proxy for that, so this asserts the thing a listener
    /// actually uses.
    #[test]
    fn capture_cues_do_not_sound_like_connection_cues() {
        let live = render_cue(AudioCue::CaptureLive);
        let stopped = render_cue(AudioCue::CaptureStopped);
        let reconnected = render_cue(AudioCue::Reconnected);
        let disconnected = render_cue(AudioCue::Disconnected);

        for (name, capture, connection) in [
            ("live/reconnected", &live, &reconnected),
            ("stopped/disconnected", &stopped, &disconnected),
        ] {
            assert_ne!(capture, connection, "{name}: identical renders");
            // The countdown makes the capture cue markedly the longer of the
            // pair. Half as long again is well past anything a listener would
            // hear as the same gesture, and it is what caught this.
            assert!(
                capture.len() > connection.len() * 3 / 2,
                "{name}: capture cue is {} samples against the connection                  cue's {} — too close to be told apart by ear",
                capture.len(),
                connection.len()
            );
        }

        // And the two that must be heard over music are not the quietest
        // things in the grammar, which they were.
        assert!(AudioCue::CaptureLive.amplitude() >= AudioCue::Reconnected.amplitude());
        assert!(AudioCue::CaptureStopped.amplitude() >= AudioCue::Disconnected.amplitude());
        // The repeated one stays out of the way; that is why it is separate.
        assert!(AudioCue::CaptureWaiting.amplitude() < AudioCue::CaptureLive.amplitude());
    }

    #[test]
    fn drop_and_resume_cues_are_audibly_different() {
        // A rider identifies these by ear alone, so they must not be the same
        // sound: the drop falls in pitch and the resume rises.
        let drop = render_cue(AudioCue::Disconnected);
        let resume = render_cue(AudioCue::Reconnected);

        assert!(!drop.is_empty() && !resume.is_empty());
        assert_ne!(drop, resume, "cues must be distinguishable");

        // Compare the dominant pitch of the first and last segments by counting
        // zero crossings; falling versus rising is the whole point.
        let crossings = |s: &[f32]| {
            s.windows(2)
                .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                .count()
        };
        let head = |s: &[f32]| crossings(&s[..s.len() / 4]);
        let tail = |s: &[f32]| crossings(&s[3 * s.len() / 4..]);

        assert!(
            head(&drop) > tail(&drop),
            "the drop cue should fall in pitch"
        );
        assert!(
            tail(&resume) > head(&resume),
            "the resume cue should rise in pitch"
        );
    }

    #[test]
    fn cues_stay_in_range_and_start_and_end_silently() {
        // Without the fade, the abrupt edges click louder than the tone itself.
        for cue in [
            AudioCue::Disconnected,
            AudioCue::Reconnected,
            AudioCue::Test,
        ] {
            let pcm = render_cue(cue);
            assert!(
                pcm.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
                "{cue:?} out of range"
            );
            assert!(pcm[0].abs() < 0.02, "{cue:?} starts with a click");
            assert!(pcm[pcm.len() - 1].abs() < 0.02, "{cue:?} ends with a click");
        }
    }

    /// Every cue, so coverage cannot silently miss a newly added one.
    const ALL_CUES: [AudioCue; 11] = [
        AudioCue::Disconnected,
        AudioCue::Reconnected,
        AudioCue::Dialing,
        AudioCue::MutedByOther,
        AudioCue::UnmutedByOther,
        AudioCue::DeafenedByOther,
        AudioCue::UndeafenedByOther,
        AudioCue::Suppressed,
        AudioCue::Unsuppressed,
        AudioCue::TransmitStart,
        AudioCue::TransmitEnd,
    ];

    #[test]
    fn every_cue_is_in_range_and_free_of_clicks() {
        for cue in ALL_CUES {
            let pcm = render_cue(cue);
            assert!(!pcm.is_empty(), "{cue:?} rendered nothing");
            assert!(
                pcm.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
                "{cue:?} out of range"
            );
            assert!(pcm[0].abs() < 0.02, "{cue:?} starts with a click");
            assert!(pcm[pcm.len() - 1].abs() < 0.02, "{cue:?} ends with a click");
        }
    }

    #[test]
    fn transmit_cues_are_short_enough_to_stay_out_of_the_way() {
        // These fire on every press. Anything long becomes intrusive within a
        // minute of riding, and delays the start of speech.
        let start = render_cue(AudioCue::TransmitStart);
        let end = render_cue(AudioCue::TransmitEnd);
        let ms = |n: usize| n as f32 * 1000.0 / SAMPLE_RATE as f32;

        assert!(
            ms(start.len()) <= 60.0,
            "press cue is {}ms",
            ms(start.len())
        );
        assert!(ms(end.len()) <= 200.0, "release cue is {}ms", ms(end.len()));
    }

    #[test]
    fn transmit_cues_sit_below_the_status_cues() {
        let peak = |c| render_cue(c).iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak(AudioCue::TransmitStart) < peak(AudioCue::Disconnected),
            "the press cue should be quieter than a status change"
        );
        assert!(peak(AudioCue::TransmitEnd) < peak(AudioCue::Disconnected));
    }

    #[test]
    fn being_unmuted_by_somebody_cannot_be_taken_for_reconnecting() {
        // Both rise. A rider who heard their microphone being opened and took
        // it for the link coming back would be on air without knowing it, so
        // the two have to differ in something a listener cannot miss: how many
        // times the figure is said, and so how long it lasts.
        let tones = |c: AudioCue| c.segments().iter().filter(|(f, _)| *f > 0.0).count();
        assert!(
            tones(AudioCue::UnmutedByOther) >= 2 * tones(AudioCue::Reconnected),
            "the unmute cue must say its figure twice"
        );
        assert!(
            render_cue(AudioCue::UnmutedByOther).len()
                > render_cue(AudioCue::Reconnected).len() * 3 / 2,
            "and last clearly longer"
        );
        // Muting stays a single falling pair: losing your microphone is worth
        // a notice, not an alarm.
        assert_eq!(tones(AudioCue::MutedByOther), 2);
    }

    #[test]
    fn the_release_cue_ends_in_a_squelch_tail() {
        // A pure tone alone sounds like a doorbell; the noise burst is what
        // makes it read as a radio.
        let pcm = render_cue(AudioCue::TransmitEnd);
        let tail = &pcm[pcm.len() * 3 / 4..];

        // Noise crosses zero far more often than a ~1 kHz tone over the same
        // span, which distinguishes the two without a spectrum analysis.
        let crossings = tail
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count();
        let tone_crossings = 2.0 * 1046.5 * tail.len() as f32 / SAMPLE_RATE as f32;
        assert!(
            crossings as f32 > tone_crossings * 1.5,
            "tail looks tonal, not like noise ({crossings} crossings)"
        );
    }

    #[test]
    fn keying_the_microphone_plays_a_cue_only_on_a_change() {
        let s = AudioShared::new();

        s.set_transmitting(true);
        assert!(s.test_tone_active(), "no cue on key down");
        let keyed = s.cue_queue.lock().len();
        assert_eq!(keyed, render_cue(AudioCue::TransmitStart).len());

        // A remote that repeats while held must not retrigger it.
        s.set_transmitting(true);
        assert_eq!(
            s.cue_queue.lock().len(),
            keyed,
            "repeat retriggered the cue"
        );

        s.set_transmitting(false);
        assert_eq!(
            s.cue_queue.lock().len(),
            render_cue(AudioCue::TransmitEnd).len(),
            "release should play the roger beep"
        );
    }

    #[test]
    fn a_new_cue_replaces_any_pending_one() {
        // A flapping connection must not queue a backlog of tones that keeps
        // playing after it settles.
        let s = AudioShared::new();
        s.play_cue(AudioCue::Disconnected);
        let first = s.cue_queue.lock().len();
        s.play_cue(AudioCue::Reconnected);
        let second = s.cue_queue.lock().len();

        assert!(first > 0 && second > 0);
        assert_eq!(
            second,
            render_cue(AudioCue::Reconnected).len(),
            "the queue should hold only the newest cue"
        );
    }

    #[test]
    fn device_selection_bumps_the_generation_the_device_thread_watches() {
        let s = AudioShared::new();
        let before = s.device_generation();

        s.set_devices(Some("Headset".into()), None);
        assert_eq!(s.devices(), (Some("Headset".to_string()), None));
        assert!(
            s.device_generation() > before,
            "the device thread only rebuilds when the generation changes"
        );

        let mid = s.device_generation();
        s.set_devices(None, Some("Speakers".into()));
        assert_eq!(s.devices(), (None, Some("Speakers".to_string())));
        assert!(s.device_generation() > mid);
    }

    /// Long enough that a wait which is genuinely running to its deadline
    /// cannot be mistaken for one that was woken, short enough that a broken
    /// signal path fails the test in a moment rather than stalling the suite.
    const NEVER: Duration = Duration::from_secs(30);

    #[test]
    fn the_worker_is_woken_by_incoming_audio_rather_than_by_a_timer() {
        let shared = Arc::new(AudioShared::new());

        // Nothing waiting: this must not return early, or the wait is not
        // actually waiting and the loop is a spin by another name.
        let start = std::time::Instant::now();
        shared.await_work(Duration::from_millis(30));
        assert!(
            start.elapsed() >= Duration::from_millis(25),
            "an idle worker should sleep to its deadline, slept {:?}",
            start.elapsed()
        );

        let waker = shared.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let mut enc = VoiceEncoder::new(Quality::Balanced).unwrap();
            let opus = enc.encode(&vec![0.1; FRAME_SAMPLES]).unwrap();
            waker.push_incoming(0, &packet(1, 0, opus, false));
        });

        let start = std::time::Instant::now();
        shared.await_work(NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the first packet of a burst has to wake the mixer itself; \
             nothing else asks for it"
        );
        handle.join().unwrap();
    }

    #[test]
    fn a_signal_arriving_while_the_worker_is_busy_is_not_lost() {
        let shared = AudioShared::new();
        // Sent while nobody is waiting, which is what happens whenever a block
        // lands mid-pass. Without the pending flag the notification would go
        // nowhere and this block would wait for the backstop instead.
        shared.signal_work();

        let start = std::time::Instant::now();
        shared.await_work(NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "work signalled before the wait began was dropped"
        );

        // And it is consumed, not sticky: a second wait has nothing to take up.
        let start = std::time::Instant::now();
        shared.await_work(Duration::from_millis(30));
        assert!(
            start.elapsed() >= Duration::from_millis(25),
            "the pending flag was never cleared, so the worker will spin"
        );
    }

    #[test]
    fn the_device_watcher_sleeps_until_the_selection_changes() {
        let shared = Arc::new(AudioShared::new());
        let generation = shared.device_generation();

        let start = std::time::Instant::now();
        shared.await_device_change(generation, Duration::from_millis(30));
        assert!(
            start.elapsed() >= Duration::from_millis(25),
            "the watcher polled instead of waiting"
        );

        let waker = shared.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            waker.set_devices(Some("Headset".into()), None);
        });

        let start = std::time::Instant::now();
        shared.await_device_change(generation, NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "changing the device must wake the thread that rebuilds the streams"
        );
        handle.join().unwrap();
    }

    #[test]
    fn a_change_that_lands_before_the_wait_does_not_sleep_through_it() {
        let shared = AudioShared::new();
        let generation = shared.device_generation();
        shared.set_devices(Some("Headset".into()), None);

        // The race this closes: the watcher reads the generation, a change
        // lands, and only then does it go to sleep — on a notification that
        // has already been sent.
        let start = std::time::Instant::now();
        shared.await_device_change(generation, NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "a device change was slept through"
        );
    }

    #[test]
    fn stopping_wakes_both_threads_instead_of_leaving_them_on_their_deadlines() {
        let shared = Arc::new(AudioShared::new());
        let generation = shared.device_generation();

        let stopper = shared.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            stopper.stop();
        });

        let start = std::time::Instant::now();
        shared.await_work(NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the DSP thread would outlive the engine by its whole timeout"
        );

        // Already stopped by now, so this must refuse to wait at all rather
        // than blocking on a notification that will never come again.
        let start = std::time::Instant::now();
        shared.await_device_change(generation, NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the device thread never noticed the engine had stopped"
        );
        handle.join().unwrap();
    }

    #[test]
    fn the_devices_start_shut() {
        let shared = AudioShared::new();
        assert!(
            !shared.audio_wanted(),
            "the microphone must not be open before anybody asks for it"
        );
    }

    #[test]
    fn asking_for_audio_wakes_the_thread_that_owns_the_streams() {
        let shared = Arc::new(AudioShared::new());
        let generation = shared.device_generation();

        let waker = shared.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            waker.set_audio_wanted(true);
        });

        let start = std::time::Instant::now();
        shared.await_device_change(generation, NEVER);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the device thread slept through a request to open the microphone"
        );
        assert!(shared.audio_wanted());
        handle.join().unwrap();
    }

    /// **The microphone has to follow the route, and it did not.**
    ///
    /// A rider in pocket mode with a helmet reported it in the plainest terms
    /// available — *the microphone didn't really switch* — and tapping either
    /// the phone or the helmet did nothing. `set_route` stored a number for
    /// the recorder's log and left the input stream bound to whatever device
    /// it had opened with, so in the listening state the detector was not
    /// hearing the phone's microphone at all. The whole feature rests on that
    /// switch: the helmet's while capturing, the phone's own while listening.
    /// **What a rider saw as "capture stopped and nothing else happens".**
    ///
    /// Handing the hands-free profile back deactivates the platform session,
    /// which stops the audio unit and takes both of the engine's streams with
    /// it — so there was no microphone to hear a tap and no speaker to play
    /// the cue that would have said so. The platform now reports the rebuild
    /// directly; this is the backstop for every cause that does not.
    #[test]
    fn an_input_that_has_stopped_delivering_rebuilds_itself() {
        let shared = AudioShared::new();
        let silence = vec![0.0f32; 480];
        let sound = {
            let mut v = vec![0.0f32; 480];
            v[7] = 0.004; // quiet, and nothing like bit-exact zero
            v
        };

        // Nothing open: an idle engine is not a dead one.
        let idle = shared.device_generation();
        for _ in 0..200 {
            shared.watch_for_dead_input(&silence);
        }
        assert_eq!(
            shared.device_generation(),
            idle,
            "a shut engine rebuilt devices for an input nobody had opened"
        );

        shared.set_audio_wanted(true);
        let blocks = (DEAD_INPUT_SAMPLES / 480) as usize;

        // **A stream that has never delivered is not a dead one.** This is the
        // guard that stops the loop, so it is asserted before anything else:
        // after a rebuild the new stream needs a moment, and taking that
        // moment for silence is what made a rider's music choppy with the
        // volume oscillating as the session was torn down over and over.
        let fresh = shared.device_generation();
        for _ in 0..(blocks * 3) {
            shared.watch_for_dead_input(&silence);
        }
        assert_eq!(
            shared.device_generation(),
            fresh,
            "rebuilt a stream that had never delivered anything — this is the loop"
        );

        // It has to work first, which is what makes going quiet a fault.
        shared.watch_for_dead_input(&sound);
        let open = shared.device_generation();

        // Half a second of digital zero, one block short.
        for _ in 0..(blocks - 1) {
            shared.watch_for_dead_input(&silence);
        }
        assert_eq!(
            shared.device_generation(),
            open,
            "rebuilt before the input had been given its half second"
        );

        shared.watch_for_dead_input(&silence);
        assert!(
            shared.device_generation() > open,
            "a dead input was left dead: no microphone, and no speaker either"
        );

        // And having asked once, it cannot ask again until the replacement
        // stream has proved itself.
        let asked = shared.device_generation();
        for _ in 0..(blocks * 3) {
            shared.watch_for_dead_input(&silence);
        }
        assert_eq!(
            shared.device_generation(),
            asked,
            "asked for a second rebuild while the first was still arriving"
        );

        // **A quiet room is not a dead stream.** One sample above zero resets
        // it, so a rider in a silent garage does not have their audio rebuilt
        // twice a second.
        assert!(shared.take_reopen_request());
        shared.watch_for_dead_input(&sound);
        let settled = shared.device_generation();
        for _ in 0..(blocks * 3) {
            shared.watch_for_dead_input(&sound);
        }
        assert_eq!(
            shared.device_generation(),
            settled,
            "a quiet microphone was mistaken for a dead one"
        );

        // And the count does not carry over from before the sound.
        for _ in 0..(blocks - 1) {
            shared.watch_for_dead_input(&silence);
        }
        assert_eq!(shared.device_generation(), settled);
    }

    #[test]
    /// **A route report is information, not an instruction.**
    ///
    /// It was briefly both, and that was wrong twice over: the code is read
    /// before the route has settled, so it often reports the old value and
    /// nothing happens; and when it does fire, it fires inside the platform's
    /// own transition, which a rider heard as music turning choppy with the
    /// volume oscillating. Following the route is commanded now — the platform
    /// says when it has rebuilt its session — and this stays a number for the
    /// log.
    fn a_route_report_does_not_rebuild_anything() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        let open = shared.device_generation();

        shared.set_route(3);
        shared.set_route(1);
        assert_eq!(
            shared.device_generation(),
            open,
            "a route report rebuilt the devices from inside a transition"
        );
        assert_eq!(shared.route(), 1, "and it is still recorded");
    }

    #[test]
    fn a_dead_stream_asks_for_the_devices_to_be_rebuilt() {
        let shared = AudioShared::new();

        // Nothing is open, so a stream reporting itself gone is a straggler
        // from a close the user asked for, not a fault to chase.
        let idle = shared.device_generation();
        shared.request_reopen();
        assert_eq!(
            shared.device_generation(),
            idle,
            "a shut engine tried to reopen devices nobody had asked for"
        );

        shared.set_audio_wanted(true);
        let open = shared.device_generation();

        shared.request_reopen();
        assert!(
            shared.device_generation() > open,
            "a dead stream left the microphone shut with nothing to reopen it"
        );

        // The same failure reported again and again — which is what a device
        // that has gone actually does — must not queue a rebuild per report.
        let asked = shared.device_generation();
        shared.request_reopen();
        shared.request_reopen();
        assert_eq!(shared.device_generation(), asked);

        assert!(shared.take_reopen_request());
        assert!(
            !shared.take_reopen_request(),
            "the request outlived the pass that acted on it"
        );
    }

    #[test]
    fn a_filling_buffer_is_not_counted_as_a_dropout() {
        // The reading that sent a rider the wrong way: every utterance begins
        // with the buffer filling to its target, producing no audio on
        // purpose, and that was counted as a gap — so raising the buffer, the
        // one control offered for the problem, made the number worse.
        let shared = AudioShared::new();
        let frames = encoded_frames(4);

        // Fewer than the target, so the buffer is still filling.
        for (i, f) in frames.into_iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64, f, false));
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        mix_speakers(&shared, &mut a, &mut b);

        assert!(
            shared.active_speakers.load(Ordering::Relaxed) > 0,
            "audio is owed, so the mixer must still be woken for it"
        );
        assert_eq!(
            shared.playing_speakers.load(Ordering::Relaxed),
            0,
            "a buffer that has not started playing was counted as playing"
        );
    }

    #[test]
    fn a_playing_buffer_is_counted() {
        // Once it is mid-stream, silence really is a hole, and the counter has
        // to see it. Enough frames to clear the target and start.
        let shared = AudioShared::new();
        for (i, f) in encoded_frames(DEFAULT_TARGET_FRAMES + 2)
            .into_iter()
            .enumerate()
        {
            shared.push_incoming(0, &packet(1, i as u64, f, false));
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        mix_speakers(&shared, &mut a, &mut b);

        assert!(
            shared.playing_speakers.load(Ordering::Relaxed) > 0,
            "a stream that is playing was invisible to the dropout counter"
        );
    }

    #[test]
    fn a_silent_capture_stream_is_noticed_without_being_told() {
        // The Android failure this exists for: the stream is taken away and
        // never says so, it simply stops calling back. The counter is the only
        // evidence, so this is the whole of the watchdog's reasoning.
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);

        // A stream that is delivering. Callbacks arrive every few
        // milliseconds, whether or not anybody is speaking — silence is still
        // samples — so movement here means alive.
        let before = shared.capture_ticks.load(Ordering::Relaxed);
        shared.capture_ticks.fetch_add(1, Ordering::Relaxed);
        assert_ne!(
            shared.capture_ticks.load(Ordering::Relaxed),
            before,
            "a live stream must look different from a dead one"
        );

        // And one that has stopped. Two reads with nothing in between is what
        // the device thread sees a second apart.
        let stalled = shared.capture_ticks.load(Ordering::Relaxed);
        assert_eq!(shared.capture_ticks.load(Ordering::Relaxed), stalled);

        // Which it answers by asking for the pair to be rebuilt.
        let generation = shared.device_generation();
        shared.request_reopen();
        assert!(
            shared.device_generation() > generation,
            "a stalled microphone was left shut with nothing to reopen it"
        );
    }

    #[test]
    fn deliberately_closing_the_devices_clears_a_pending_recovery() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        shared.request_reopen();

        // Giving the devices back on purpose settles whatever the dying
        // streams said on the way down. Left standing, the next call would
        // wait out the recovery pause before its microphone opened.
        shared.set_audio_wanted(false);
        assert!(!shared.take_reopen_request());
    }

    #[test]
    fn a_failed_reopen_waits_for_the_route_and_stops_retrying() {
        let now = Instant::now();
        let mut pending = FailedReopen::schedule(None, 7, ReopenTarget::Pair, now);
        for i in 0..REOPEN_RETRIES {
            let retry = pending.expect("a refused reopen left nothing to recover the streams");
            let failed_at = now + REOPEN_INTERVAL * u32::from(i);
            assert_eq!(
                retry.delay(7, true, false, failed_at),
                Some(REOPEN_INTERVAL)
            );
            let next_attempt = failed_at + REOPEN_INTERVAL;
            assert_eq!(
                retry.delay(7, true, false, next_attempt),
                Some(Duration::ZERO)
            );
            pending = FailedReopen::schedule(pending, 7, ReopenTarget::Pair, next_attempt);
        }
        assert!(
            pending.is_none(),
            "a device that never came back retried forever"
        );
    }

    #[test]
    fn a_failed_reopen_cannot_outlive_the_request_that_owned_it() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        let gen = shared.device_generation();
        let now = Instant::now();
        let retry = FailedReopen::schedule(None, gen, ReopenTarget::Pair, now).unwrap();
        assert_eq!(retry.delay(gen, false, false, now), None);

        shared.set_audio_wanted(false);
        shared.set_audio_wanted(true);
        assert_eq!(
            retry.delay(
                shared.device_generation(),
                shared.audio_wanted(),
                false,
                now,
            ),
            None,
            "an old retry leaked into a different call"
        );
    }

    #[test]
    fn output_only_recovery_can_retry_tap_input_without_retrying_the_pair() {
        let now = Instant::now();
        let pair = FailedReopen::schedule(None, 7, ReopenTarget::Pair, now).unwrap();
        let last_pair = FailedReopen {
            remaining: 1,
            ..pair
        };
        let tap = FailedReopen::schedule(Some(last_pair), 7, ReopenTarget::TapInput, now).unwrap();
        assert!(tap.target == ReopenTarget::TapInput);
        assert_eq!(tap.remaining, REOPEN_RETRIES);

        let due = now + REOPEN_INTERVAL;
        assert_eq!(tap.delay(7, true, true, due), Some(Duration::ZERO));
        assert_eq!(tap.delay(7, true, false, due), None, "taps were disarmed");
        assert_eq!(tap.delay(7, false, true, due), None, "audio was released");
        assert_eq!(tap.delay(8, true, true, due), None, "capture mode changed");
    }

    #[test]
    fn an_interruption_blocks_reopens_but_keeps_current_capture_intent() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        shared.request_reopen();
        shared.set_platform_audio_interrupted(true);
        let held = shared.device_generation();

        assert!(shared.platform_interrupted());
        assert!(!shared.take_reopen_request(), "a queued reopen survived");
        shared.request_reopen();
        assert!(
            !shared.set_capture_wanted(false),
            "must not wait for an open"
        );
        assert!(!shared.capture_wanted(), "the Pocket timeout was forgotten");
        assert_eq!(shared.device_generation(), held);

        shared.set_platform_audio_interrupted(false);
        assert!(!shared.platform_interrupted());
        assert!(shared.device_generation() > held);
        assert!(shared.take_reopen_request());
    }

    #[test]
    fn ending_an_interruption_does_not_restore_released_audio() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        shared.set_platform_audio_interrupted(true);
        shared.set_audio_wanted(false);
        shared.set_platform_audio_interrupted(false);
        assert!(!shared.audio_wanted());
        assert!(!shared.take_reopen_request());
    }

    #[test]
    fn interrupted_playback_drops_queued_and_incoming_voice_but_accepts_live_voice_after() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        let frames = encoded_frames(DEFAULT_TARGET_FRAMES + 2);
        let (mut scratch, mut mixed) = (Vec::new(), Vec::new());

        for (i, frame) in frames.iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64, frame.clone(), false));
        }
        mix_speakers(&shared, &mut scratch, &mut mixed);
        assert!(!shared.playback_queue.lock().is_empty());
        assert!(!shared.speakers.lock().is_empty());

        shared.set_platform_audio_interrupted(true);
        assert!(
            shared.playback_queue.lock().is_empty(),
            "already mixed audio waited for the headset to return"
        );
        assert!(
            shared.speakers.lock().is_empty(),
            "not-yet-mixed voice waited for the headset to return"
        );
        for (i, frame) in frames.iter().enumerate() {
            shared.push_incoming(0, &packet(1, 100 + i as u64, frame.clone(), false));
        }
        assert!(
            shared.speakers.lock().is_empty(),
            "voice received while Siri held audio was queued"
        );

        shared.set_platform_audio_interrupted(false);
        for (i, frame) in frames.iter().enumerate() {
            shared.push_incoming(0, &packet(1, 150 + i as u64, frame.clone(), false));
        }
        mix_speakers(&shared, &mut scratch, &mut mixed);
        assert!(shared.playback_queue.lock().is_empty());
        assert!(
            shared.speakers.lock().is_empty(),
            "voice arrived after Siri but before the output stream reopened"
        );
        shared.finish_interrupted_playout(shared.device_generation());

        for (i, frame) in frames.into_iter().enumerate() {
            shared.push_incoming(0, &packet(1, 200 + i as u64, frame, false));
        }
        mix_speakers(&shared, &mut scratch, &mut mixed);
        assert!(
            !shared.playback_queue.lock().is_empty(),
            "new voice could not start after Siri"
        );
    }

    #[test]
    fn the_caller_is_told_whether_the_device_opened() {
        let shared = Arc::new(AudioShared::new());
        shared.set_audio_wanted(true);

        let opener = shared.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            opener.publish_open(Err("no input device available".into()));
        });

        // The reason has to reach the caller: this is the one failure here a
        // rider can act on, and it happens as they try to join a server.
        assert_eq!(
            shared.await_open(NEVER),
            Err("no input device available".to_string())
        );
        handle.join().unwrap();
    }

    #[test]
    fn a_device_that_never_answers_is_a_failure_not_a_success() {
        let shared = AudioShared::new();
        shared.set_audio_wanted(true);
        assert!(
            shared.await_open(Duration::from_millis(30)).is_err(),
            "a silent timeout must not read as an open microphone"
        );
    }

    #[test]
    fn asking_again_after_a_refusal_retries() {
        let shared = AudioShared::new();

        shared.set_audio_wanted(true);
        shared.publish_open(Err("device busy".into()));
        let after_failure = shared.device_generation();

        // The headset has been given up by whatever had it. Asking again has
        // to actually try again rather than hand back the old refusal.
        shared.set_audio_wanted(true);
        assert!(
            shared.device_generation() > after_failure,
            "a retry after a refused open was swallowed"
        );

        shared.publish_open(Ok(()));
        assert_eq!(shared.await_open(NEVER), Ok(()));

        // And once it is open, asking again does nothing: this runs on every
        // connect, and rebuilding a working stream would cut the audio.
        let settled = shared.device_generation();
        shared.set_audio_wanted(true);
        assert_eq!(
            shared.device_generation(),
            settled,
            "an already-open device was needlessly reopened"
        );
    }

    #[test]
    fn the_capture_cues_stay_inside_the_telephone_band() {
        // These play while the headset is on hands-free, where CVSD gives
        // roughly 300–3400 Hz. A tone outside that is perfectly audible on a
        // desk and simply missing on the bike, which is the worst way for a
        // cue to be wrong: it would be a rider told nothing, with everything
        // working in every test anybody would run indoors.
        for cue in [
            AudioCue::CaptureWaiting,
            AudioCue::CaptureLive,
            AudioCue::CaptureStopped,
        ] {
            for (hz, _) in cue.segments() {
                // 0 is a gap and a negative frequency is a noise burst.
                if *hz <= 0.0 {
                    continue;
                }
                assert!(
                    (300.0..=3400.0).contains(hz),
                    "{cue:?} has a {hz} Hz tone, outside what hands-free carries"
                );
            }
        }

        // The countdown resolves onto the pitch that already means "you are on
        // air", so the grammar extends rather than competing with itself.
        let live = AudioCue::CaptureLive.segments();
        let keyed = AudioCue::TransmitStart.segments();
        assert_eq!(
            live.last().map(|(hz, _)| *hz),
            keyed.first().map(|(hz, _)| *hz),
            "the live cue should land on the transmit pitch"
        );

        // And stopping mirrors it, closing on the squelch that already means
        // "I have stopped transmitting".
        let stopped = AudioCue::CaptureStopped.segments();
        assert_eq!(
            stopped.first().map(|(hz, _)| *hz),
            live.last().map(|(hz, _)| *hz),
            "stopping should start from where going live ended"
        );
        assert!(
            stopped.last().map(|(hz, _)| *hz < 0.0).unwrap_or(false),
            "the stop cue should end in a squelch tail"
        );
    }

    #[test]
    fn the_armed_cue_counts_out_the_taps_it_is_asking_for() {
        let shared = AudioShared::new();
        let beat = render_segments(&[(660.0, 120)], AudioCue::CaptureWaiting.amplitude()).len();

        // One beat per tap, with the gaps between them but none on the end: the
        // pattern should finish on a sound, so its end is where the rider hears
        // it rather than a quarter-second later.
        for taps in 2u8..=4 {
            shared.cue_queue.lock().clear();
            shared.play_tap_armed_cue(taps);
            let gaps = render_segments(&[(0.0, 250)], 0.0).len() * (taps as usize - 1);
            assert_eq!(
                shared.cue_queue.lock().len(),
                beat * taps as usize + gaps,
                "{taps} taps should be counted out as {taps} beats"
            );
        }

        // Clamped rather than trusted. A zero would render silence and a large
        // number would play for minutes, and a cue is the wrong place to
        // discover a bad setting.
        shared.cue_queue.lock().clear();
        shared.play_tap_armed_cue(0);
        let two = shared.cue_queue.lock().len();
        shared.cue_queue.lock().clear();
        shared.play_tap_armed_cue(2);
        assert_eq!(
            two,
            shared.cue_queue.lock().len(),
            "0 taps should clamp to 2"
        );

        shared.cue_queue.lock().clear();
        shared.play_tap_armed_cue(200);
        let many = shared.cue_queue.lock().len();
        shared.cue_queue.lock().clear();
        shared.play_tap_armed_cue(4);
        assert_eq!(
            many,
            shared.cue_queue.lock().len(),
            "an absurd count should clamp to 4"
        );
    }

    #[test]
    fn a_quieter_cue_cannot_cut_off_a_more_important_one() {
        let shared = AudioShared::new();

        // The renderer is deterministic — fixed-seed noise and fixed ramps — so
        // "was this left alone" is an exact question rather than a length
        // comparison.
        shared.play_cue(AudioCue::Disconnected);
        let important: Vec<f32> = shared.cue_queue.lock().iter().copied().collect();
        assert!(!important.is_empty());

        shared.play_cue(AudioCue::ParticipantJoined);
        let after: Vec<f32> = shared.cue_queue.lock().iter().copied().collect();
        assert_eq!(
            after, important,
            "somebody joining talked over the connection dropping"
        );

        // Equal priority still replaces, which is the behaviour the
        // replace-rather-append rule exists for: a flapping connection must not
        // build a backlog.
        shared.cue_queue.lock().clear();
        shared.play_cue(AudioCue::Suppressed);
        let suppressed: Vec<f32> = shared.cue_queue.lock().iter().copied().collect();
        shared.play_cue(AudioCue::Unsuppressed);
        let unsuppressed: Vec<f32> = shared.cue_queue.lock().iter().copied().collect();
        assert_ne!(
            unsuppressed, suppressed,
            "an equal-priority cue was dropped instead of replacing"
        );

        // The half of that which matters most: both halves of a lost/restored
        // pair sit at one level, so "restored" is never swallowed by "lost"
        // still playing. Ranking them apart leaves a rider believing they are
        // still offline, which is worse than having heard neither.
        shared.cue_queue.lock().clear();
        shared.play_cue(AudioCue::Disconnected);
        shared.play_cue(AudioCue::Reconnected);
        assert_eq!(
            shared.cue_queue.lock().len(),
            render_cue(AudioCue::Reconnected).len(),
            "coming back was silenced by having gone"
        );

        // **An empty queue outranks a stale priority.** This is the failure the
        // emptiness check exists to make impossible: a high-priority cue that
        // has finished must not swallow everything quieter for the rest of the
        // session.
        shared.cue_queue.lock().clear();
        shared.play_cue(AudioCue::Disconnected);
        shared.cue_queue.lock().clear();
        shared.play_cue(AudioCue::ParticipantJoined);
        assert!(
            !shared.cue_queue.lock().is_empty(),
            "a finished cue's priority was still blocking later ones"
        );
    }

    #[test]
    fn listening_only_is_asked_for_once_and_never_by_default() {
        let shared = AudioShared::new();

        // Every caller that never mentions capture gets today's behaviour.
        assert!(
            shared.capture_wanted(),
            "capture has to default on, or every existing caller changes meaning"
        );

        // Nothing to rebuild while the devices are not wanted at all: the next
        // open reads the flag, so bumping the generation here would be a
        // reopen of nothing.
        // The return value is "a rebuild was started", and it is what the
        // caller waits on: `await_open` blocks until the device thread
        // publishes an outcome, so waiting when nothing was asked for is a
        // ten-second stall.
        let idle = shared.device_generation();
        assert!(
            !shared.set_capture_wanted(false),
            "a rebuild was claimed while the devices were closed"
        );
        assert!(!shared.capture_wanted());
        assert_eq!(
            shared.device_generation(),
            idle,
            "the devices were reopened while they were closed"
        );

        shared.set_audio_wanted(true);
        shared.publish_open(Ok(()));
        let open = shared.device_generation();

        // Asking for what is already true must not rebuild the pair: each
        // rebuild renegotiates an SCO link, which is a second or two and is
        // audible in the helmet.
        assert!(
            !shared.set_capture_wanted(false),
            "a capture state that had not changed claimed a rebuild"
        );
        assert_eq!(
            shared.device_generation(),
            open,
            "a capture state that had not changed still reopened the devices"
        );

        // And a real change does, because the two profiles disagree about the
        // sample rate and both streams are built from what the device reports.
        assert!(
            shared.set_capture_wanted(true),
            "a transition did not report a rebuild to wait for"
        );
        assert!(
            shared.device_generation() > open,
            "a transition did not reopen"
        );
    }

    #[test]
    fn closing_the_devices_throws_away_what_was_in_flight() {
        let shared = AudioShared::new();
        shared
            .capture_queue
            .lock()
            .extend(std::iter::repeat_n(0.5, 480));
        shared
            .playback_queue
            .lock()
            .extend(std::iter::repeat_n(0.5, 480));
        shared
            .echo_reference
            .lock()
            .extend(std::iter::repeat_n(0.5, 480));
        for (i, f) in encoded_frames(3).into_iter().enumerate() {
            shared.push_incoming(0, &packet(1, i as u64, f, false));
        }
        shared.store_level(-12.0);
        shared.speech_detected.store(true, Ordering::Relaxed);

        shared.discard_in_flight();

        // Otherwise the next call opens with a fragment of the last one still
        // queued, and the far end hears a bark of stale audio.
        assert!(shared.capture_queue.lock().is_empty());
        assert!(shared.playback_queue.lock().is_empty());
        assert!(shared.echo_reference.lock().is_empty());
        assert!(shared.speakers.lock().is_empty());
        // And a bar frozen at the last level anybody spoke at reads as a live
        // microphone, which is precisely the claim this change exists to stop
        // the app making.
        assert_eq!(shared.input_level_db(), SILENT_DB);
        assert!(!shared.speech_detected());
    }

    #[test]
    fn stream_keys_are_unique_per_slot() {
        assert_ne!(stream_key(0, 1), stream_key(1, 1));
        assert_ne!(stream_key(0, 1), stream_key(0, 2));
        assert_eq!(stream_key(0, 1), stream_key(0, 1));
        // A large session id must not bleed into the slot bits.
        assert_ne!(stream_key(0, u32::MAX), stream_key(1, 0));
    }

    /// The contract the capture-on-demand call order rests on.
    ///
    /// **A connect in the listening state has to say "no capture" *before*
    /// the devices open, and this is why that is allowed to work.** Said
    /// afterwards it is too late: the open has already happened, and on iOS
    /// the session is `.playback` with zero input channels, so building an
    /// input stream fails inside cpal with "channel count must be at least 1"
    /// and takes the whole connect down. That shipped in build 154.
    ///
    /// Two halves, and the second is the one that makes the first safe:
    /// setting the flag before the devices are wanted must **not** ask for a
    /// rebuild — there is nothing to rebuild and the caller would wait on an
    /// open that never comes — and the flag must still be there for the open
    /// to read when it happens.
    #[test]
    fn capture_can_be_declined_before_the_devices_are_ever_opened() {
        let shared = AudioShared::new();
        assert!(
            shared.capture_wanted(),
            "the default has to be capture, or every non-on-demand connect              would come up deaf"
        );

        // No devices yet. Nothing to rebuild, so nothing to wait for.
        assert!(
            !shared.set_capture_wanted(false),
            "asking before the devices are open must not request a rebuild"
        );
        assert!(!shared.capture_wanted(), "and the flag must have taken");

        // Which is what the open then reads. `build_streams` consults exactly
        // this, and skips the input half when it is false.
        shared.set_audio_wanted(true);
        assert!(
            !shared.capture_wanted(),
            "the open must see the intent that was declared before it"
        );
    }

    #[test]
    fn overlapping_catchup_speaker_has_no_fifty_hz_dropouts() {
        let shared = AudioShared::new();
        shared.set_normalise_levels(false);

        let mut enc = VoiceEncoder::new(Quality::Balanced).unwrap();
        let silence_pkt = enc.encode(&[0.0f32; FRAME_SAMPLES]).unwrap();
        for i in 0..DEFAULT_TARGET_FRAMES {
            let seq = i as u64 * SEQ_UNITS_PER_FRAME;
            shared.push_incoming(0, &packet(1, seq, silence_pkt.clone(), false));
        }

        // Speaker 2 arrives with a 3-second backlog while speaker 1 paces at 1.0x.
        let tone_frames = encoded_frames(150);
        for (i, f) in tone_frames.into_iter().enumerate() {
            let seq = i as u64 * SEQ_UNITS_PER_FRAME;
            shared.push_incoming(0, &packet(2, seq, f, false));
        }

        let (mut scratch, mut mixed) = (Vec::new(), Vec::new());
        let rounds = 60usize;
        for r in 0..rounds {
            let seq = (DEFAULT_TARGET_FRAMES + r) as u64 * SEQ_UNITS_PER_FRAME;
            shared.push_incoming(0, &packet(1, seq, silence_pkt.clone(), false));
            mix_speakers(&shared, &mut scratch, &mut mixed);
            assert_eq!(mixed.len(), FRAME_SAMPLES, "round {r} returned short mix");
            if r >= 15 {
                let tail_rms = crate::audio::dsp::rms(&mixed[FRAME_SAMPLES * 3 / 4..]);
                assert!(
                    tail_rms > 0.05,
                    "round {r} had a 50 Hz tail dropout (rms={tail_rms})"
                );
            }
        }

        let speakers = shared.speakers.lock();
        let (_, decoded) = speakers[&stream_key(0, 2)].frame_counts();
        assert!(
            decoded > 75,
            "overlapping catch-up speaker only decoded {decoded} frames in {rounds} rounds"
        );
    }

    #[test]
    fn back_to_back_utterances_and_late_packet_across_mix_speakers() {
        let shared = AudioShared::new();
        let frames = encoded_frames(DEFAULT_TARGET_FRAMES + 4);

        // Utterance 1 ends at seq 8, with seq 6 delayed.
        shared.push_incoming(0, &packet(1, 0, frames[0].clone(), false));
        shared.push_incoming(0, &packet(1, 2, frames[1].clone(), false));
        shared.push_incoming(0, &packet(1, 4, frames[2].clone(), false));
        shared.push_incoming(0, &packet(1, 8, frames[3].clone(), true));

        let (mut scratch, mut mixed) = (Vec::new(), Vec::new());
        // Plays 0, 2, 4, and conceals 6; seq 8 (terminator) remains queued.
        for _ in 0..4 {
            mix_speakers(&shared, &mut scratch, &mut mixed);
            assert_eq!(mixed.len(), FRAME_SAMPLES);
        }

        // Late packet 6 before seq 8 drains must not wipe seq 8.
        shared.push_incoming(0, &packet(1, 6, frames[2].clone(), false));
        {
            let speakers = shared.speakers.lock();
            let buf = &speakers[&stream_key(0, 1)];
            assert_eq!(buf.buffered(), 1);
            assert_eq!(buf.late_packets(), 1);
        }

        // Drain seq 8.
        mix_speakers(&shared, &mut scratch, &mut mixed);
        assert_eq!(mixed.len(), FRAME_SAMPLES);

        // Before reaping: another late packet 6 and the first frame of a
        // monotonic second utterance arrive.
        shared.push_incoming(0, &packet(1, 6, frames[2].clone(), false));
        shared.push_incoming(0, &packet(1, 10, frames[4].clone(), false));

        mix_speakers(&shared, &mut scratch, &mut mixed);
        assert!(
            mixed.is_empty(),
            "second utterance bypassed target backlog via stale finished flag"
        );
        {
            let speakers = shared.speakers.lock();
            let buf = speakers
                .get(&stream_key(0, 1))
                .expect("speaker should not be reaped once utterance 2 started");
            assert_eq!(buf.buffered(), 1);
            assert_eq!(buf.late_packets(), 2);
        }

        let rest = &frames[5..4 + DEFAULT_TARGET_FRAMES];
        for (idx, f) in rest.iter().enumerate() {
            let seq = 12 + idx as u64 * SEQ_UNITS_PER_FRAME;
            shared.push_incoming(0, &packet(1, seq, f.clone(), false));
        }
        mix_speakers(&shared, &mut scratch, &mut mixed);
        assert_eq!(mixed.len(), FRAME_SAMPLES);
    }

    #[test]
    fn preview_worker_drops_chain_on_idle_timeout_and_reinitializes() {
        let shared = Arc::new(AudioShared::new());
        let (tx, rx) = std::sync::mpsc::channel::<Vec<f32>>();
        let generation = shared.preview_generation.load(Ordering::Acquire);
        *shared.preview_tx.lock() = Some(tx);

        let timeout = Duration::from_millis(30);
        let worker_shared = Arc::clone(&shared);
        let handle = std::thread::spawn(move || {
            preview_worker_with_timeout(worker_shared, rx, generation, timeout);
        });

        let samples = vec![0.0f32; FRAME_SIZE * 2];
        assert_eq!(shared.preview_push_processed(&samples), samples.len());
        handle.join().unwrap();

        assert!(
            shared.preview_tx.lock().is_none(),
            "idle timeout should clear preview_tx and drop the preview chain"
        );
        assert_eq!(shared.preview_queued(), samples.len());

        // Subsequent pushes lazily respawn the worker and chain.
        shared.preview_clear();
        assert_eq!(shared.preview_push_processed(&samples), samples.len());
        assert!(shared.preview_tx.lock().is_some());
        shared.stop();
        assert!(shared.preview_tx.lock().is_none());
    }

    #[test]
    fn render_segments_matches_exact_sample_count() {
        let segments = [(440.0, 120), (0.0, 250), (-1.0, 40)];
        let expected: usize = segments
            .iter()
            .map(|&(_, ms)| (SAMPLE_RATE as u64 * ms as u64 / 1000) as usize)
            .sum();
        let pcm = render_segments(&segments, 0.25);
        assert_eq!(pcm.len(), expected);
    }
}
