//! Per-speaker jitter buffer.
//!
//! Packets arrive late, early, out of order or not at all — especially over
//! cellular while moving. The buffer trades a little latency for continuity:
//! it holds a small backlog so a late packet still arrives before its turn, and
//! uses Opus FEC/PLC to fill genuine gaps rather than clicking.

use std::collections::{BTreeMap, VecDeque};

use super::codec::{VoiceDecoder, FRAME_SAMPLES, SAMPLE_RATE};
use super::dsp::LevelNormalizer;
use super::stretch::TimeCompressor;
use crate::error::Result;

/// Loudness every speaker is brought towards, in dBFS.
const NORMALISE_TARGET_DB: f32 = -20.0;

/// Starting backlog, in 20 ms frames.
///
/// Ten frames is 200 ms. It was three — 60 ms — which is the textbook answer
/// for a fixed line and the wrong one for a phone on a motorway: the buffer
/// spent its time climbing out of gaps rather than holding a margin. A fifth
/// of a second of mouth-to-ear delay is still short of what interrupts the
/// rhythm of a conversation; a dropout is not.
pub const DEFAULT_TARGET_FRAMES: usize = 10;

/// The shallowest backlog a rider may ask for, in frames.
///
/// Two frames is 40 ms. One would mean no margin at all — every packet that
/// arrives a millisecond late is a gap — so the bottom of the range stops one
/// short of useless rather than at zero.
pub const MIN_TARGET_FRAMES: usize = 2;

/// Never *aim* for more than this; beyond it we are adding delay, not
/// resilience.
///
/// Distinct from how much the buffer may end up holding, which is
/// [`MAX_BUFFERED_MS`] and far larger. This is the cushion the buffer builds
/// on purpose and pays for in mouth-to-ear delay on every word; that is the
/// backlog it will tolerate having been handed all at once, and gets rid of.
pub const MAX_TARGET_FRAMES: usize = 25;

/// The most audio the buffer will hold, however it got there.
///
/// Ten seconds, and it used to be 1.2 — beyond which the whole buffer was
/// thrown away as a stuck or hostile sender. That is the right reflex for a
/// sender numbering its packets nonsensically and the wrong one for the case
/// it actually fired on: a rider goes under a bridge, the link stalls, and
/// every packet held up somewhere in the network arrives at once. Discarding
/// them loses the words. Holding them and playing them off quickly does not —
/// see [`Self::playout_speed`].
///
/// Ten seconds is where holding stops being worth it: a reply to something
/// said ten seconds ago has missed its moment whatever it says.
const MAX_BUFFERED_MS: u64 = 10_000;

/// Backlog above the target that is tolerated before playback speeds up.
///
/// Ordinary jitter puts a few frames extra in hand and takes them out again;
/// speeding up for that would mean the pitch-period cutter running almost all
/// the time for no gain the listener could name.
const CATCH_UP_MARGIN_MS: u64 = 120;

/// Excess backlog at which playback reaches [`MAX_PLAYOUT_SPEED`].
///
/// A second of unwanted delay is worth clearing at full speed. Between the
/// margin and here the speed is proportional, so a small overshoot is taken
/// out gently and a large one urgently.
const CATCH_UP_RANGE_MS: u64 = 1_000;

/// Fastest the backlog is ever played off.
///
/// Two. Speech stays comfortably intelligible at twice its rate — faster than
/// anyone talks, but the same voice saying the same words — and past that it
/// stops being listening and starts being work.
pub const MAX_PLAYOUT_SPEED: f32 = 2.0;

/// How quickly the speed moves towards where the backlog says it should be,
/// per frame played.
///
/// Separate rates, and slow ones. A step change in speed is heard as a lurch,
/// and the way to get one is to let the speed track the backlog exactly: the
/// backlog is what the speed is changing, so the two chase each other. Rising
/// a little faster than falling settles it, and 0.10 over 20 ms frames is
/// about a third of a second to take up a change.
const SPEED_ATTACK: f32 = 0.10;
const SPEED_RELEASE: f32 = 0.05;

/// How far out of step a packet must be before it counts as a new stream
/// rather than a late or reordered one.
///
/// A minute of frames. Real lateness is milliseconds; anything beyond this is
/// a talker who stopped and started again, and treating the two the same is
/// how the start of an utterance goes missing.
const RESTART_GAP_FRAMES: u64 = 3_000;

/// How many frames in a row may be invented before the buffer gives up and
/// skips to the next real packet.
///
/// Opus concealment extrapolates convincingly for a frame or two and then
/// decays into a wind-like hiss. The silence between two sentences is a gap of
/// exactly this kind — hundreds of slots that were never sent — so without a
/// bound the buffer fills every pause with noise until the next word arrives.
const MAX_CONSECUTIVE_CONCEALS: u32 = 5;

/// Mixer rounds a short burst may wait for company before playing anyway.
///
/// The target backlog assumes more is coming. A burst shorter than it never
/// arrives at that threshold, so without this it waits for a transmission that
/// already ended and is simply never heard — which is what a voice hovering at
/// the sender's activation threshold produces, over and over.
const STALL_ROUNDS_BEFORE_START: u32 = 40;

/// Level reported for a speaker producing nothing.
pub const SILENT_DB: f32 = -120.0;

/// How quickly a meter falls once a speaker stops, in dB per idle round.
///
/// Fast enough that the meter empties as speech ends, slow enough that the
/// gaps between words do not make it flicker.
const LEVEL_DECAY_DB: f32 = 1.5;

/// Buffers and decodes one speaker's stream.
pub struct SpeakerBuffer {
    decoder: VoiceDecoder,
    /// Pending Opus packets keyed by sequence number.
    pending: BTreeMap<u64, Vec<u8>>,
    /// Oldest sequence seen in this utterance, retained after playback starts.
    burst_first_seq: Option<u64>,
    /// Sequence we expect to play next.
    next_seq: Option<u64>,
    target: usize,
    /// Consecutive concealed frames, used to grow the buffer under bad jitter.
    recent_losses: u32,
    /// Frames invented since the last real one, bounding a concealment run.
    concealed_run: u32,
    /// Frames played since the last loss, used to shrink it again.
    clean_run: u32,
    /// True once the sender has signalled end of transmission for the current
    /// burst, cleared once the burst drains or a newer utterance arrives.
    finished: bool,
    /// Sequence number of the terminator packet for the current or last ended
    /// burst.
    terminator_seq: Option<u64>,
    /// True once `pop` emptied `pending` after a terminator and before any new
    /// utterance started.
    drained_after_terminator: bool,
    /// Terminator sequence of an already-drained burst, retained until the next
    /// utterance starts playing so late stragglers cannot slip in while refilling.
    ended_seq: Option<u64>,
    /// Packets dropped because they arrived too late to play.
    late_packets: u64,
    /// How far the sequence advances per packet, in 10 ms units.
    ///
    /// Sequence counts 10 ms units, so a sender using 20 ms frames steps by
    /// two and one using 60 ms by six. Assuming one leaves a phantom gap
    /// between every packet, which the buffer then fills with invented audio —
    /// most of the stream, synthesised.
    ///
    /// Taken from the packet rather than inferred from the numbering, because
    /// the two cannot be told apart by numbering: every other packet lost from
    /// a 10 ms sender looks exactly like an intact 20 ms one. The packet says
    /// how long it is, so there is nothing to guess.
    stride: Option<u64>,
    /// Whether playback is under way, as opposed to still filling up.
    ///
    /// The target backlog is a threshold for *starting*, not a condition for
    /// every frame. Requiring it continuously means the cushion is never spent
    /// — the buffer holds frames back while the speaker goes silent for want
    /// of them — which turns ordinary jitter into a hole in the audio.
    playing: bool,
    /// Per-speaker loudness correction, so everyone arrives at a similar level.
    normalizer: LevelNormalizer,
    /// Whether that correction is applied at all.
    normalise: bool,
    /// The backlog this buffer returns to on a clean link, in frames.
    ///
    /// The rider's setting rather than a constant. [`Self::target`] still moves
    /// above it by itself when the link misbehaves; this is the floor it comes
    /// back down to, so somebody riding a route with known bad coverage can
    /// stop it having to relearn that on every call.
    base_target: usize,
    /// Frames handed out that were invented rather than decoded, cumulative.
    ///
    /// Synthesised audio and real audio sound alike enough to argue about;
    /// counting them apart settles whether a hiss is something the buffer made
    /// up or something the far end actually sent.
    concealed_total: u64,
    /// Frames handed out that came from a real packet, cumulative.
    decoded_total: u64,
    /// Times a gap opened that had to be concealed, cumulative.
    ///
    /// Counted per run rather than per frame: one packet lost in transit is
    /// one loss however many frames it takes to cover, and counting frames
    /// would make a single stumble look like a collapsing link.
    loss_events: u64,
    /// Mixer rounds spent holding audio that is not yet judged ready.
    stalled_rounds: u32,
    /// Smoothed output level in dBFS, for this speaker's meter.
    ///
    /// Measured after decoding rather than taken from the roster, because the
    /// server never says who is talking — that is only knowable from the audio
    /// actually arriving.
    level_db: f32,
    /// The sequence slot the last [`Self::pop`] filled, real or concealed.
    ///
    /// Not the same as counting frames handed out. The buffer gives up on a
    /// gap it cannot plausibly conceal and jumps to whatever it is holding, so
    /// the play head moves further than the output does — after a burst, frame
    /// number n of the output is no longer slot n of the stream. Anything
    /// asking *when* a frame belongs, rather than how many there have been,
    /// has to read it from here.
    played_slot: Option<u64>,
    /// Removes pitch periods so a backlog can be played off faster than it
    /// arrived without the voice changing pitch.
    compressor: TimeCompressor,
    /// The rate the backlog is currently being played off at, 1.0 upwards.
    speed: f32,
    /// Decoded (and possibly time-compressed) PCM queued for fixed-size mixing.
    pcm_out: VecDeque<f32>,
    /// Reusable scratch buffer for [`Self::pop_samples`].
    decode_scratch: Vec<f32>,
    /// The opening of a sender's next burst, numbered from zero again, that
    /// arrived while the previous burst's terminated tail was still queued.
    /// Held apart so neither is lost, and started once that tail drains.
    next_burst: Vec<(u64, Vec<u8>, bool)>,
}

impl SpeakerBuffer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            decoder: VoiceDecoder::new()?,
            pending: BTreeMap::new(),
            burst_first_seq: None,
            next_seq: None,
            target: DEFAULT_TARGET_FRAMES,
            base_target: DEFAULT_TARGET_FRAMES,
            recent_losses: 0,
            concealed_run: 0,
            clean_run: 0,
            finished: false,
            terminator_seq: None,
            drained_after_terminator: false,
            ended_seq: None,
            late_packets: 0,
            stride: None,
            playing: false,
            normalizer: LevelNormalizer::new(NORMALISE_TARGET_DB),
            normalise: true,
            concealed_total: 0,
            decoded_total: 0,
            loss_events: 0,
            stalled_rounds: 0,
            level_db: SILENT_DB,
            played_slot: None,
            compressor: TimeCompressor::new(),
            speed: 1.0,
            pcm_out: VecDeque::new(),
            decode_scratch: Vec::with_capacity(FRAME_SAMPLES),
            next_burst: Vec::new(),
        })
    }

    /// Turns loudness correction on or off.
    ///
    /// Worth being able to remove: an automatic gain that adapts on the gaps
    /// between sentences raises the far end's room tone towards the target and
    /// is heard as a hiss that comes up after every sentence. The normaliser
    /// no longer adapts on a speaker's background (see [`LevelNormalizer`]),
    /// but the gain it holds from their speech still applies to the gaps, so
    /// being able to take it out of the chain still settles in seconds whether
    /// it is the cause of a hiss.
    pub fn set_normalisation(&mut self, on: bool) {
        self.normalise = on;
    }

    /// Sets the backlog this buffer holds on a clean link, in frames.
    ///
    /// Raising it takes effect at once, because a rider changing this is
    /// answering a call that is stuttering now. Lowering it does not pull
    /// frames back out of a buffer that is already deeper — that would open
    /// exactly the gap the setting exists to close — so the surplus is given
    /// back the ordinary way, by the clean-run rule below.
    pub fn set_base_target(&mut self, frames: usize) {
        let frames = frames.clamp(MIN_TARGET_FRAMES, MAX_TARGET_FRAMES);
        if frames == self.base_target {
            return;
        }
        self.base_target = frames;
        if self.target < frames {
            self.target = frames;
        }
    }

    /// `(invented, decoded)` frames handed out so far.
    pub fn frame_counts(&self) -> (u64, u64) {
        (self.concealed_total, self.decoded_total)
    }

    /// Gaps this speaker's stream has had to conceal.
    pub fn loss_events(&self) -> u64 {
        self.loss_events
    }

    /// Packets dropped because they arrived too late to be played.
    pub fn late_packets(&self) -> u64 {
        self.late_packets
    }

    /// Current loudness correction for this speaker, in dB.
    pub fn normalisation_gain_db(&self) -> f32 {
        self.normalizer.gain_db()
    }

    pub fn target_frames(&self) -> usize {
        self.target
    }

    /// Sequence slot the last frame handed out belongs to.
    ///
    /// `None` before anything has played. Unchanged when [`Self::pop`] returns
    /// nothing, so a caller can tell how long the head has been stuck.
    pub fn play_slot(&self) -> Option<u64> {
        self.played_slot
    }

    pub fn buffered(&self) -> usize {
        self.pending.len()
    }

    pub fn is_finished(&self) -> bool {
        (self.finished || self.drained_after_terminator)
            && self.pending.is_empty()
            && self.pcm_out.is_empty()
            && self.next_burst.is_empty()
    }

    fn restart_utterance(&mut self, terminator: bool, sequence: u64) {
        self.pending.clear();
        self.burst_first_seq = Some(sequence);
        self.next_seq = None;
        self.finished = terminator;
        self.terminator_seq = if terminator { Some(sequence) } else { None };
        self.drained_after_terminator = false;
        self.ended_seq = None;
        self.playing = false;
        self.recent_losses = 0;
        self.concealed_run = 0;
        self.clean_run = 0;
        self.played_slot = None;
        self.compressor.reset();
        self.speed = 1.0;
    }

    fn mark_terminator(&mut self, sequence: u64) {
        let newest = self.pending.keys().next_back().copied();
        if newest.is_some_and(|last| last > sequence) {
            return;
        }
        self.terminator_seq = Some(self.terminator_seq.map_or(sequence, |t| t.max(sequence)));
        self.finished = true;
        self.drained_after_terminator = false;
    }

    /// Accepts a packet. Packets older than the play head are discarded.
    pub fn push(&mut self, sequence: u64, opus: Vec<u8>, terminator: bool) {
        // A sender that numbers each burst from zero can re-key while the
        // previous burst's terminated tail is still queued. Its sequence 0 is
        // then behind the play head, but it is a new burst, not a late packet:
        // hold it, and what follows it, until the tail has played out.
        if let Some(end) = self
            .terminator_seq
            .filter(|_| !self.drained_after_terminator)
        {
            // Before anything has played there is no play head yet; a zero at
            // or below the oldest held packet is then the new burst too,
            // rather than a replacement for the old burst's own sequence 0.
            let behind = match self.next_seq {
                Some(n) => sequence < n,
                None => self.pending.keys().next().is_some_and(|&f| sequence <= f),
            };
            let rekey = behind && sequence == 0;
            if !rekey && !self.next_burst.is_empty() {
                let newest_next = self
                    .next_burst
                    .iter()
                    .map(|(seq, _, _)| *seq)
                    .max()
                    .unwrap_or(0);
                let old_range =
                    sequence <= end && self.burst_first_seq.is_some_and(|first| sequence >= first);
                // There is no burst ID. Prefer the queued burst when the
                // counters overlap; route a late tail back only when it is
                // in the old range and well ahead of the queued play order.
                if old_range && sequence > newest_next.saturating_add(2 * self.step()) {
                    if self.next_seq.is_none_or(|next| sequence >= next)
                        && !self.pending.contains_key(&sequence)
                    {
                        self.queue_current_packet(sequence, opus);
                    } else {
                        // Never replay an old duplicate or decoded slot
                        // after resetting the sequence counter.
                        self.late_packets += 1;
                    }
                    return;
                }
            }
            if rekey || !self.next_burst.is_empty() {
                if self.next_burst.len() < self.max_buffered_frames() {
                    self.next_burst.push((sequence, opus, terminator));
                }
                return;
            }
        }
        if self.terminator_seq.is_some_and(|t| sequence > t) {
            // A new utterance with higher monotonic sequence numbers has begun
            // before the buffer was reaped.
            self.finished = terminator;
            self.drained_after_terminator = false;
            self.terminator_seq = if terminator { Some(sequence) } else { None };
        } else if self.drained_after_terminator {
            let restart = sequence == 0
                || self
                    .ended_seq
                    .is_some_and(|e| e.saturating_sub(sequence) > RESTART_GAP_FRAMES);
            if restart {
                self.restart_utterance(terminator, sequence);
            } else {
                self.late_packets += 1;
                return;
            }
        } else if self
            .ended_seq
            .is_some_and(|e| sequence <= e && e - sequence <= RESTART_GAP_FRAMES)
        {
            self.late_packets += 1;
            return;
        } else if let Some(next) = self.next_seq {
            if sequence < next {
                // A sender that numbers each transmission from zero puts every
                // burst after the first behind the play head, where it would
                // be discarded in full as arriving too late.
                //
                // Only restart when the gap exceeds any plausible network
                // lateness, or when the previous burst drained without a
                // terminator and nothing is buffered. A late packet from inside
                // or before an active terminator is never a restart.
                let restart = next - sequence > RESTART_GAP_FRAMES
                    || (self.terminator_seq.is_none_or(|t| sequence > t)
                        && !self.playing
                        && self.pending.is_empty());
                if restart {
                    self.restart_utterance(terminator, sequence);
                } else {
                    // Too late to be useful; its slot has already been played.
                    self.late_packets += 1;
                    return;
                }
            } else if terminator {
                self.mark_terminator(sequence);
            }
        } else if terminator {
            self.mark_terminator(sequence);
        }
        self.queue_current_packet(sequence, opus);
    }

    fn queue_current_packet(&mut self, sequence: u64, opus: Vec<u8>) {
        self.stalled_rounds = 0;
        self.burst_first_seq = Some(
            self.burst_first_seq
                .map_or(sequence, |first| first.min(sequence)),
        );
        self.pending.insert(sequence, opus);

        // Past the ceiling, give up the *oldest* audio rather than all of it.
        //
        // Which end matters. Clearing the buffer discards a talker's whole
        // sentence for the crime of arriving in one lump, and losing the newest
        // would mean holding ten seconds of stale speech while ignoring what is
        // being said now. Dropping from the front is the only end that leaves
        // the listener with the most recent thing that was said.
        //
        // No resynchronisation is needed afterwards. The play head is now far
        // behind what is held, which `pop` already recognises as a gap too wide
        // to conceal, and it jumps to what is there.
        let cap = self.max_buffered_frames();
        while self.pending.len() > cap {
            let Some(oldest) = self.pending.keys().next().copied() else {
                break;
            };
            self.pending.remove(&oldest);
        }
    }

    /// The most frames this buffer will hold, from the sender's frame length.
    ///
    /// Counted in time rather than packets, because frame length is the
    /// sender's choice and Opus allows 10 through 60 ms: a fixed packet count
    /// is six times as much audio from one client as from another.
    fn max_buffered_frames(&self) -> usize {
        // Sequence counts 10 ms units, so the step *is* the frame length in
        // hundredths of a second.
        let frame_ms = self.step() * 10;
        (MAX_BUFFERED_MS / frame_ms).max(1) as usize
    }

    /// How much audio is held, in milliseconds.
    pub fn buffered_ms(&self) -> u64 {
        self.pending.len() as u64 * self.step() * 10
    }

    /// The rate the backlog is currently being played off at.
    ///
    /// 1.0 unless the buffer is holding materially more than it means to.
    pub fn playout_speed(&self) -> f32 {
        self.speed
    }

    /// Moves the playout speed towards what the backlog calls for.
    ///
    /// Proportional, not a switch. A buffer two frames past the margin has
    /// nothing wrong with it and should be nudged; one holding four seconds
    /// should be emptied as fast as the listener can follow. Anything in
    /// between gets something in between, and the smoothing keeps the change
    /// itself from being the audible part.
    fn advance_speed(&mut self) {
        let excess = self
            .buffered_ms()
            .saturating_sub(self.target as u64 * self.step() * 10)
            .saturating_sub(CATCH_UP_MARGIN_MS);
        let reach = (excess as f32 / CATCH_UP_RANGE_MS as f32).clamp(0.0, 1.0);
        let want = 1.0 + reach * (MAX_PLAYOUT_SPEED - 1.0);

        let glide = if want > self.speed {
            SPEED_ATTACK
        } else {
            SPEED_RELEASE
        };
        self.speed += (want - self.speed) * glide;
        self.settle_speed();
    }

    /// Lets the catch-up rate fall back while nothing is being played.
    ///
    /// Time passes whether or not the buffer has anything to hand over, and a
    /// rate left standing from the last catch-up would be spent on the opening
    /// of the next utterance — frames that arrived on time and do not need
    /// hurrying. Without this the only thing that brings the speed down is
    /// playing, which is precisely what a drained buffer is not doing.
    fn relax_speed(&mut self) {
        self.speed += (1.0 - self.speed) * SPEED_RELEASE;
        self.settle_speed();
    }

    /// Snaps to exactly 1.0 near the bottom, and forgets any debt when it gets
    /// there — a fraction of a period owed from a catch-up that is over would
    /// be paid by cutting the first word of the next one.
    fn settle_speed(&mut self) {
        if (self.speed - 1.0).abs() < 0.01 {
            self.speed = 1.0;
            self.compressor.reset();
        }
    }

    /// How far the sequence advances per packet, once known.
    fn step(&self) -> u64 {
        self.stride.unwrap_or(1).max(1)
    }

    /// Reads the packet's own duration and records it as the sequence step.
    fn observe_stride(&mut self, packet: &[u8]) {
        let Ok(samples) = opus::packet::get_nb_samples(packet, SAMPLE_RATE) else {
            return;
        };
        // 10 ms at 48 kHz is 480 samples, and that is the unit the sequence
        // counts in.
        let units = (samples / 480) as u64;
        if units > 0 {
            self.stride = Some(units);
        }
    }

    /// Whether this stream has started playing, as against still filling up.
    ///
    /// The difference matters to the dropout counter. A buffer that is filling
    /// is doing what it was asked to do and the listener hears silence because
    /// nobody has said anything yet; a buffer that was playing and has run dry
    /// is a hole in the middle of a sentence. Only the second is a fault.
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    fn packet_ready(&self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        self.playing
            || self.finished
            || self.pending.len() >= self.target
            || self.stalled_rounds >= STALL_ROUNDS_BEFORE_START
    }

    /// True when there is something to play.
    ///
    /// The target backlog gates the *start* of a burst only. Once playing,
    /// anything held is played: holding a frame back because the backlog is
    /// thinner than we would like produces the silence it was meant to
    /// prevent.
    pub fn ready(&self) -> bool {
        !self.pcm_out.is_empty() || self.packet_ready()
    }

    /// Records a round in which this speaker held audio but was not played.
    ///
    /// Waiting for the backlog to reach the target is right while a burst is
    /// still arriving and wrong once it has ended, and the difference is only
    /// visible as time passing with nothing new turning up.
    pub fn note_waiting(&mut self) {
        self.stalled_rounds = self.stalled_rounds.saturating_add(1);
        self.relax_speed();
        self.decay_level();
    }

    /// Current smoothed level in dBFS.
    pub fn level_db(&self) -> f32 {
        self.level_db
    }

    /// Lets the meter fall while this speaker produces nothing.
    pub fn decay_level(&mut self) {
        self.level_db = (self.level_db - LEVEL_DECAY_DB).max(SILENT_DB);
    }

    fn note_empty_after_terminator(&mut self) {
        self.playing = false;
        if self.finished {
            self.drained_after_terminator = true;
            self.ended_seq = self.terminator_seq;
            self.finished = false;
            self.next_seq = None;
            self.start_next_burst();
        }
    }

    /// Starts the burst held in [`Self::next_burst`], now that the previous
    /// one has played out in full.
    fn start_next_burst(&mut self) {
        let held = std::mem::take(&mut self.next_burst);
        let Some(&(first, _, _)) = held.first() else {
            return;
        };
        self.restart_utterance(false, first);
        for (sequence, opus, terminator) in held {
            self.pending.insert(sequence, opus);
            if terminator {
                self.mark_terminator(sequence);
            }
        }
    }

    fn note_post_pop_state(&mut self, popped_seq: u64) {
        if self.ended_seq.is_some_and(|e| popped_seq > e) {
            self.ended_seq = None;
        }
        if self.pending.is_empty() {
            self.note_empty_after_terminator();
        } else {
            self.playing = true;
        }
    }

    /// Produces the next frame of PCM, concealing genuine losses.
    ///
    /// Returns `None` only when nothing is held at all. `out` is resized to
    /// whatever the packet contains: frame length is the sender's choice, and
    /// Opus allows 10 through 60 ms.
    ///
    /// Every call either plays a packet or conceals a bounded number of times,
    /// so the buffer always moves forward. An earlier version predicted the
    /// next sequence number and waited for it to arrive; when the prediction
    /// stepped over a packet — trivially possible, since the step is the frame
    /// length and a stream can resume on any boundary — the head marched past
    /// audio it was still holding and concealed for ever, producing endless
    /// hiss with a perfectly good packet sitting in the queue.
    pub fn pop(&mut self, out: &mut Vec<f32>) -> Option<usize> {
        let available = match self.pending.keys().next().copied() {
            Some(seq) => seq,
            None => {
                // Genuinely run dry: refill to the target before starting
                // again, rather than stuttering along one frame at a time.
                self.note_empty_after_terminator();
                self.relax_speed();
                return None;
            }
        };
        self.playing = true;
        self.stalled_rounds = 0;
        // Read the backlog before this call spends any of it, so the speed is
        // set by what is actually in hand.
        self.advance_speed();
        let next = self.next_seq.unwrap_or(available);

        // Conceal only for a packet or two that plausibly went missing in
        // transit, and never for long. A wider gap is the silence between two
        // utterances — not damage to repair, but audio that was never sent —
        // and extrapolating across it is heard as a hiss before every word.
        let gap = available.saturating_sub(next);
        let conceal = available > next
            && gap <= self.step() * 2
            && self.concealed_run < MAX_CONSECUTIVE_CONCEALS;

        if conceal {
            self.played_slot = Some(next);
            self.next_seq = Some(next + self.step());
            self.clean_run = 0;
            // One run of concealment is one event, however many frames it
            // spans. Counting each frame separately lets a single pause look
            // like a burst of loss and deepen the buffer for a link that is
            // behaving perfectly.
            if self.concealed_run == 0 {
                self.recent_losses += 1;
                self.loss_events += 1;
            }
            self.concealed_run += 1;
            if self.recent_losses > 3 && self.target < MAX_TARGET_FRAMES {
                // Jitter is getting worse; buffer more.
                self.target += 1;
                self.recent_losses = 0;
            }

            self.concealed_total += 1;
            out.resize(FRAME_SAMPLES, 0.0);
            // The FEC copy inside the next packet beats interpolation — but
            // only the packet immediately after this slot carries a copy of
            // *this* frame. Opus puts the redundant copy of frame N inside
            // packet N+1 and nowhere else.
            //
            // **So a two-packet gap must not reach for it.** The packet in
            // hand is then N+2, whose FEC is a copy of N+1: decoding it here
            // plays the wrong frame in this slot, and the next call plays the
            // same frame again in its own. Measured in
            // `tests/fec_alignment.rs`, which had a double loss playing frame
            // 2 twice and frame 1 never.
            //
            // Concealing this one without FEC is not a loss of protection: on
            // the next call `next` has advanced, the packet in hand is exactly
            // one step ahead of it, and the FEC lands on the slot it belongs
            // to. One frame of the pair is properly recovered instead of
            // neither.
            let fec = if available == next + self.step() {
                self.pending.get(&available).cloned()
            } else {
                None
            };
            let n = self.decoder.decode_lost(fec.as_deref(), out).ok()?;
            if self.normalise {
                // Invented audio: gain applied, nothing learned from it.
                self.normalizer.process_concealed(&mut out[..n]);
            }
            return Some(self.compressor.process(out, n, self.speed));
        }

        // Otherwise play what is actually held, wherever it sits. Removing a
        // packet on every non-concealing call is what guarantees progress.
        let packet = self.pending.remove(&available)?;
        self.observe_stride(&packet);
        self.played_slot = Some(available);
        self.next_seq = Some(available + self.step());
        self.concealed_run = 0;
        self.decoded_total += 1;
        self.clean_run += 1;
        if self.clean_run > 250 && self.target > self.base_target {
            // Sustained clean playback: give the latency back.
            self.target -= 1;
            self.clean_run = 0;
        }

        // Ask the packet how much room it needs before handing it a buffer.
        let needed = opus::packet::get_nb_samples(&packet, SAMPLE_RATE)
            .unwrap_or(FRAME_SAMPLES)
            .max(FRAME_SAMPLES);
        out.resize(needed, 0.0);
        let Ok(n) = self.decoder.decode(&packet, out) else {
            self.note_post_pop_state(available);
            return None;
        };
        // Normalise here rather than in the mixer so each speaker's gain tracks
        // that speaker, not whatever the mix happens to contain.
        if self.normalise {
            self.normalizer.process(&mut out[..n]);
        }
        // Shorten the frame if the backlog is deeper than it should be. The
        // mixer is paced by the playback queue, so handing it less audio for
        // the same packet is exactly what makes the buffer drain faster than
        // real time — there is no clock to tell, only how much is produced.
        let n = self.compressor.process(out, n, self.speed);

        // Rises immediately and falls gradually, so a meter tracks speech
        // rather than flickering on every syllable boundary.
        let level = super::dsp::to_dbfs(super::dsp::rms(&out[..n]));
        self.level_db = if level > self.level_db {
            level
        } else {
            (self.level_db - LEVEL_DECAY_DB).max(level)
        };

        // That was the last frame held: rebuild a cushion before starting again
        // rather than stuttering along one frame at a time.
        self.note_post_pop_state(available);
        Some(n)
    }

    /// Fills `out` with up to `out.len()` decoded PCM samples.
    ///
    /// Pulls packets through [`Self::pop`] until `out.len()` samples are queued
    /// or no more packets are ready, so a speaker catching up at `speed > 1.0`
    /// produces a full mixer frame instead of dropping out at 50 Hz.
    pub fn pop_samples(&mut self, out: &mut [f32]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let mut scratch = std::mem::take(&mut self.decode_scratch);
        while self.pcm_out.len() < out.len() && self.packet_ready() {
            let Some(n) = self.pop(&mut scratch) else {
                break;
            };
            self.pcm_out.extend(&scratch[..n]);
        }
        self.decode_scratch = scratch;

        let n = out.len().min(self.pcm_out.len());
        for slot in &mut out[..n] {
            *slot = self.pcm_out.pop_front().unwrap_or(0.0);
        }
        n
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.burst_first_seq = None;
        self.next_burst.clear();
        self.pcm_out.clear();
        self.next_seq = None;
        self.finished = false;
        self.terminator_seq = None;
        self.drained_after_terminator = false;
        self.ended_seq = None;
        self.playing = false;
        self.recent_losses = 0;
        self.concealed_run = 0;
        self.clean_run = 0;
        self.played_slot = None;
        self.compressor.reset();
        self.speed = 1.0;
        self.normalizer.reset();
        let _ = self.decoder.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::codec::{Quality, VoiceEncoder};

    /// Sequence numbers count 10 ms units and every test frame is 20 ms, so a
    /// conforming sender numbers them in twos.
    fn seq(index: usize) -> u64 {
        index as u64 * 2
    }

    /// Counts frames that actually decode to audio, not concealment.
    fn drain(b: &mut SpeakerBuffer, limit: usize) -> usize {
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        let mut heard = 0;
        for _ in 0..limit {
            match b.pop(&mut out) {
                Some(_) => heard += 1,
                None => break,
            }
        }
        heard
    }

    #[test]
    fn a_second_utterance_is_heard_after_the_sender_restarts_its_counter() {
        // The failure this guards against is not silence, it is the *start* of
        // every utterance after the first going missing, and more of it the
        // longer the session runs — which sounds like a choppy network and is
        // not one.
        let packets = frames(12);
        let mut b = SpeakerBuffer::new().unwrap();

        for (i, p) in packets.iter().take(5).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        // Releasing the key sends a terminator, exactly as the engine does.
        b.push(seq(5), packets[5].clone(), true);
        assert!(drain(&mut b, 6) > 0, "the first burst should be heard");

        // The talker starts again, and the counter begins at zero.
        for (i, p) in packets.iter().skip(6).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        assert!(
            drain(&mut b, 6) > 0,
            "the second burst was discarded as arriving too late"
        );
    }

    #[test]
    fn a_re_key_from_zero_while_the_last_tail_is_queued_keeps_both() {
        // A quick push-to-talk re-key from a sender that numbers every burst
        // from zero: the new burst opens while the previous terminator is still
        // waiting to be played.
        let packets = frames(12);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(5).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        b.push(seq(5), packets[5].clone(), true);
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        let mut rounds = 0;
        while b.play_slot().is_none() && rounds < 20 {
            b.pop(&mut out);
            rounds += 1;
        }
        assert!(b.play_slot().is_some(), "the first burst never started");
        assert!(b.buffered() > 0, "the tail drained before the re-key");

        for (i, p) in packets.iter().skip(6).enumerate() {
            b.push(seq(i), p.clone(), i == 5);
        }
        assert_eq!(b.late_packets, 0, "the new burst was dropped as late");

        for _ in 0..40 {
            b.pop(&mut out);
        }
        assert_eq!(b.decoded_total, 12, "a frame of either burst was lost");
        assert!(b.is_finished());
    }

    #[test]
    fn a_delayed_tail_frame_still_plays_in_its_original_burst() {
        let packets = frames(5);
        let mut b = SpeakerBuffer::new().unwrap();
        let mut out = Vec::new();
        b.push(100, packets[0].clone(), false);
        b.push(104, packets[2].clone(), true);
        assert!(b.pop(&mut out).is_some());

        // The new utterance re-keys from zero. Sequence 102 arrived after it
        // but is still in time for the previous utterance's unplayed slot.
        b.push(0, packets[3].clone(), false);
        b.push(102, packets[1].clone(), false);
        assert!(b.pop(&mut out).is_some());
        assert_eq!(b.play_slot(), Some(102));
        assert_eq!(b.frame_counts(), (0, 2), "the old slot was concealed");

        // A duplicate from the already played old slot must not be queued
        // for the new utterance.
        b.push(102, packets[1].clone(), false);
        assert_eq!(b.late_packets(), 1);
        b.push(2, packets[4].clone(), true);
        drain(&mut b, 8);
        assert_eq!(b.frame_counts(), (0, 5));
        assert!(b.is_finished());
    }

    #[test]
    fn a_re_key_from_zero_before_anything_played_keeps_both() {
        // Both bursts land while the receive buffer is still filling, before
        // the first pop: there is no play head yet.
        let packets = frames(12);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(5).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        b.push(seq(5), packets[5].clone(), true);
        assert!(b.play_slot().is_none());
        for (i, p) in packets.iter().skip(6).enumerate() {
            b.push(seq(i), p.clone(), i == 5);
        }
        assert_eq!(b.buffered(), 6, "the new burst overwrote the old one");

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..40 {
            b.pop(&mut out);
        }
        assert_eq!(b.decoded_total, 12, "a frame of either burst was lost");
        assert!(b.is_finished());
    }

    #[test]
    fn a_sender_stepping_in_ten_millisecond_units_is_not_treated_as_loss() {
        // Mumble numbers sequences in 10 ms units, so 20 ms frames step by two
        // and 60 ms frames by six. Assuming one leaves a phantom gap between
        // every packet, and the buffer fills each one with invented audio —
        // most of the stream, synthesised, which sounds like a broken link on
        // a link that is fine.
        // Our own frames are 20 ms, so a conforming sender numbers them 0, 2,
        // 4, ... The buffer must read that from the packets, not assume 1.
        let stride = 2u64;
        let packets = frames(8);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().enumerate() {
            b.push(i as u64 * stride, p.clone(), false);
        }

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..packets.len() {
            assert!(b.pop(&mut out).is_some());
        }
        assert_eq!(b.buffered(), 0, "real packets were skipped or concealed");
        assert_eq!(
            b.target_frames(),
            DEFAULT_TARGET_FRAMES,
            "phantom gaps were counted as loss and grew the buffer"
        );
    }

    #[test]
    fn a_burst_shorter_than_the_target_is_still_played() {
        // The target backlog assumes more is coming. A voice hovering at the
        // sender's activation threshold — a growl, typically — chatters into
        // bursts of one or two frames, and without a way out those wait for a
        // transmission that already ended and are never heard at all. It comes
        // through perfectly once the sender transmits continuously, which is
        // what points at the burst length rather than the audio.
        let packets = frames(2);
        let mut b = SpeakerBuffer::new().unwrap();
        b.push(0, packets[0].clone(), false);
        b.push(seq(1), packets[1].clone(), false);

        assert!(
            !b.ready(),
            "should wait a little for the rest of the burst first"
        );
        for _ in 0..STALL_ROUNDS_BEFORE_START {
            b.note_waiting();
        }
        assert!(b.ready(), "a short burst was never played");

        let mut out = Vec::new();
        assert!(b.pop(&mut out).is_some());
    }

    #[test]
    fn waiting_resets_when_more_of_the_burst_turns_up() {
        // The wait is for a burst that has ended. While one is still arriving,
        // the backlog should be allowed to build as intended.
        let packets = frames(3);
        let mut b = SpeakerBuffer::new().unwrap();
        b.push(0, packets[0].clone(), false);
        for _ in 0..STALL_ROUNDS_BEFORE_START - 1 {
            b.note_waiting();
        }
        b.push(seq(1), packets[1].clone(), false);
        assert!(!b.ready(), "the wait should have restarted");
    }

    #[test]
    fn a_packet_the_step_would_skip_is_still_played() {
        // With a 20 ms frame the play head moves in twos, so a stream that
        // resumes on an odd boundary lands between steps. Predicting the next
        // number and waiting for it marched the head straight past a packet
        // still sitting in the queue, and concealed for ever — endless hiss
        // with perfectly good audio held and unreachable. One finger snap was
        // enough to trigger it.
        let packets = frames(2);
        let mut b = SpeakerBuffer::new().unwrap();
        b.push(0, packets[0].clone(), false);

        let mut out = Vec::new();
        assert!(b.pop(&mut out).is_some(), "first packet should play");

        // Head is now at 2; this one lands at 1, between steps.
        b.push(1, packets[1].clone(), false);

        let (invented_before, _) = b.frame_counts();
        for _ in 0..50 {
            if b.buffered() == 0 {
                break;
            }
            b.pop(&mut out);
        }
        let (invented_after, decoded) = b.frame_counts();

        assert_eq!(b.buffered(), 0, "the packet was never reached");
        assert_eq!(decoded, 2, "the odd-numbered packet was never decoded");
        assert!(
            invented_after - invented_before <= MAX_CONSECUTIVE_CONCEALS as u64,
            "invented {} frames rather than playing what was held",
            invented_after - invented_before
        );
    }

    #[test]
    fn frames_longer_than_twenty_milliseconds_are_played_not_dropped() {
        // Frame length is the sender's choice, and Mumble exposes it as a
        // setting. Handing a 40 or 60 ms packet a 20 ms buffer makes the decode
        // fail for want of room, and the packet is then dropped in silence —
        // heard as a word that simply is not there, only from the people whose
        // client happens to be configured that way.
        // The raw encoder, because ours deliberately accepts only 20 ms.
        let mut enc =
            opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
        for units in [4usize, 6] {
            let samples = units * 480;
            let pcm: Vec<f32> = (0..samples)
                .map(|i| {
                    let t = i as f32 / 48_000.0;
                    (2.0 * std::f32::consts::PI * 180.0 * t).sin() * 0.3
                })
                .collect();
            let packet = enc.encode_vec_float(&pcm, 4000).unwrap();

            let mut b = SpeakerBuffer::new().unwrap();
            b.push(0, packet, true);
            let mut out = vec![0.0f32; FRAME_SAMPLES];
            let decoded = b.pop(&mut out);
            assert_eq!(
                decoded,
                Some(samples),
                "a {}ms packet was dropped instead of played",
                units * 10
            );
        }
    }

    #[test]
    fn crossing_a_pause_invents_nothing_at_all() {
        // Not merely bounded: zero. Even a few frames of extrapolation across
        // a pause is heard as a hiss immediately before every word, because it
        // lands in the silence right where the ear is waiting for speech.
        let packets = frames(6);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(3).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..3 {
            b.pop(&mut out);
        }

        // The next word, after a pause far longer than any lost packet.
        let resume = seq(3) + 120;
        for (i, p) in packets.iter().skip(3).enumerate() {
            b.push(resume + seq(i), p.clone(), false);
        }

        let before = b.buffered();
        b.pop(&mut out);
        assert_eq!(
            b.buffered(),
            before - 1,
            "a frame was invented crossing the pause instead of playing the word"
        );
    }

    #[test]
    fn a_word_survives_a_lost_terminator() {
        // The terminator is one packet. If losing it costs the whole next
        // word — discarded as arriving too late — then every so often a word
        // simply is not there, which is far worse than the tone it marks.
        let packets = frames(6);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(3).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        while b.ready() {
            b.pop(&mut out);
        }

        // No terminator arrived, and the talker starts again from zero.
        for (i, p) in packets.iter().skip(3).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        assert!(
            b.buffered() > 0,
            "the next word was discarded because the terminator went missing"
        );
    }

    #[test]
    fn a_pause_between_sentences_is_skipped_not_synthesised() {
        // A pause is hundreds of slots that were never sent. Concealing them
        // all fills the silence with the hiss Opus decays into, and counts
        // every one as loss — which drives the target to its ceiling, where a
        // short utterance can never reach it and is never heard at all.
        let packets = frames(8);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(4).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..4 {
            b.pop(&mut out);
        }

        // A second and a half of silence, then talking resumes.
        let resume = seq(4) + 150;
        for (i, p) in packets.iter().skip(4).enumerate() {
            b.push(resume + seq(i), p.clone(), false);
        }

        let mut invented = 0;
        for _ in 0..40 {
            if b.buffered() == 0 {
                break;
            }
            b.pop(&mut out);
            invented += 1;
        }
        assert!(
            invented <= 4 + MAX_CONSECUTIVE_CONCEALS as usize,
            "spent {invented} frames crossing a pause"
        );
        assert_eq!(
            b.target_frames(),
            DEFAULT_TARGET_FRAMES,
            "a pause was mistaken for packet loss and deepened the buffer"
        );
    }

    #[test]
    fn the_backlog_is_spent_rather_than_hoarded() {
        // The target is a threshold for starting, not a condition for every
        // frame. Holding frames back whenever the backlog dips below it means
        // the cushion is never actually used, and every late packet becomes a
        // hole — heard as continuous choppiness on an otherwise fine link.
        let packets = frames(DEFAULT_TARGET_FRAMES + 1);
        let mut b = SpeakerBuffer::new().unwrap();

        for (i, p) in packets.iter().take(DEFAULT_TARGET_FRAMES).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        assert!(b.ready(), "should start once the target backlog is there");

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert!(b.pop(&mut out).is_some());

        // Now thinner than the target, but playing: it must keep going.
        assert!(b.buffered() < DEFAULT_TARGET_FRAMES);
        assert!(
            b.ready(),
            "a playing buffer refused to spend the backlog it exists to hold"
        );
        assert!(b.pop(&mut out).is_some());
    }

    #[test]
    fn the_rider_sets_the_floor_the_buffer_returns_to() {
        let mut b = SpeakerBuffer::new().unwrap();
        assert_eq!(b.target_frames(), DEFAULT_TARGET_FRAMES);

        // Asking for more takes effect now. Somebody changing this is
        // answering audio that is breaking up as they listen to it.
        b.set_base_target(MAX_TARGET_FRAMES);
        assert_eq!(b.target_frames(), MAX_TARGET_FRAMES);

        // Asking for less does not throw away a cushion already held: pulling
        // frames back out is the gap the setting exists to close. The clean-run
        // rule gives the latency back once the link has earned it.
        b.set_base_target(MIN_TARGET_FRAMES);
        assert_eq!(b.target_frames(), MAX_TARGET_FRAMES);

        // And nothing outside the range the interface offers gets through.
        b.set_base_target(usize::MAX);
        assert_eq!(b.target_frames(), MAX_TARGET_FRAMES);
    }

    #[test]
    fn running_dry_refills_before_starting_again() {
        // Once genuinely empty, stuttering along one frame at a time is worse
        // than pausing to rebuild a cushion.
        // Enough to fill the buffer and one to offer afterwards, counted off
        // the target rather than written out: the default is a tuning decision
        // and this test is about the refill rule, not about its value.
        let packets = frames(DEFAULT_TARGET_FRAMES + 1);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(DEFAULT_TARGET_FRAMES).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        while b.ready() {
            b.pop(&mut out);
        }
        assert_eq!(b.buffered(), 0);

        b.push(1000, packets[DEFAULT_TARGET_FRAMES].clone(), false);
        assert!(
            !b.ready(),
            "one frame after running dry should rebuild, not restart instantly"
        );
    }

    #[test]
    fn a_straggler_is_dropped_while_a_stream_is_playing() {
        // Mid-stream, a packet whose slot has already played is useless and
        // must not rewind playback.
        //
        // Once the stream has drained the buffer accepts it instead: a low
        // number then is far more likely to be a talker starting again after a
        // lost terminator than a straggler, and replaying a few milliseconds
        // is a much smaller harm than dropping a whole word.
        let packets = frames(6);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().enumerate() {
            b.push(1000 + seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..3 {
            b.pop(&mut out);
        }
        assert!(b.buffered() > 0, "should still be mid-stream");

        let before = b.buffered();
        b.push(1000, packets[0].clone(), false);
        assert_eq!(b.buffered(), before, "a straggler should not be accepted");
    }

    #[test]
    fn a_long_pause_does_not_have_to_be_concealed_frame_by_frame() {
        // Between two utterances the sequence jumps by however long the pause
        // was. Concealing every slot would invent audio for a silence nobody
        // talked through and delay the next burst until it finished.
        let packets = frames(4);
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, p) in packets.iter().take(2).enumerate() {
            b.push(seq(i), p.clone(), false);
        }
        drain(&mut b, 2);

        for (i, p) in packets.iter().skip(2).enumerate() {
            b.push(50_000 + seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert!(b.pop(&mut out).is_some());
        assert!(
            b.buffered() <= 1,
            "the pause was concealed instead of skipped"
        );
    }

    fn frames(n: usize) -> Vec<Vec<u8>> {
        let mut enc = VoiceEncoder::new(Quality::Balanced).unwrap();
        (0..n)
            .map(|i| {
                let pcm: Vec<f32> = (0..FRAME_SAMPLES)
                    .map(|s| {
                        let t = (i * FRAME_SAMPLES + s) as f32 / 48000.0;
                        (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.4
                    })
                    .collect();
                enc.encode(&pcm).unwrap()
            })
            .collect()
    }

    #[test]
    fn plays_frames_in_order() {
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, f) in frames(5).into_iter().enumerate() {
            b.push(seq(i), f, false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..5 {
            assert_eq!(b.pop(&mut out), Some(FRAME_SAMPLES));
        }
        assert_eq!(b.pop(&mut out), None, "buffer should be drained");
    }

    #[test]
    fn reorders_out_of_order_arrivals() {
        let mut b = SpeakerBuffer::new().unwrap();
        let f = frames(4);
        // Deliver 0, 2, 1, 3.
        b.push(seq(0), f[0].clone(), false);
        b.push(seq(2), f[2].clone(), false);
        b.push(seq(1), f[1].clone(), false);
        b.push(seq(3), f[3].clone(), false);

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        // All four should play without any concealment.
        for _ in 0..4 {
            assert_eq!(b.pop(&mut out), Some(FRAME_SAMPLES));
        }
        assert_eq!(b.buffered(), 0);
    }

    #[test]
    fn conceals_a_missing_frame_instead_of_stalling() {
        let mut b = SpeakerBuffer::new().unwrap();
        let f = frames(4);
        b.push(seq(0), f[0].clone(), false);
        // frame 1 never arrives
        b.push(seq(2), f[2].clone(), false);
        b.push(seq(3), f[3].clone(), false);

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert_eq!(b.pop(&mut out), Some(FRAME_SAMPLES)); // 0
                                                          // Slot 1 is concealed rather than skipped or stalled.
        assert_eq!(b.pop(&mut out), Some(FRAME_SAMPLES));
        assert!(out.iter().all(|s| s.is_finite()));
        assert_eq!(b.pop(&mut out), Some(FRAME_SAMPLES)); // 2
        assert_eq!(b.pop(&mut out), Some(FRAME_SAMPLES)); // 3
    }

    #[test]
    fn discards_packets_that_arrive_far_too_late() {
        let mut b = SpeakerBuffer::new().unwrap();
        let f = frames(6);
        for (i, p) in f.iter().enumerate().take(4) {
            b.push(seq(i), p.clone(), false);
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..2 {
            b.pop(&mut out);
        }
        // Turning up mid-stream, its slot already played: it must not rewind.
        let before = b.buffered();
        b.push(seq(0), f[0].clone(), false);
        assert_eq!(b.buffered(), before, "stale packet was buffered");
    }

    #[test]
    fn grows_the_buffer_under_sustained_loss() {
        let mut b = SpeakerBuffer::new().unwrap();
        let start = b.target_frames();
        let f = frames(40);
        // Deliver only every other frame, forcing repeated concealment.
        for (i, p) in f.iter().enumerate() {
            if i % 2 == 0 {
                b.push(seq(i), p.clone(), false);
            }
        }
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..40 {
            b.pop(&mut out);
        }
        assert!(
            b.target_frames() > start,
            "buffer should deepen when the link is jittery"
        );
        assert!(b.target_frames() <= MAX_TARGET_FRAMES);
    }

    #[test]
    fn terminator_marks_the_stream_finished() {
        let mut b = SpeakerBuffer::new().unwrap();
        let f = frames(2);
        b.push(seq(0), f[0].clone(), false);
        b.push(seq(1), f[1].clone(), true);
        assert!(!b.is_finished(), "still has audio to play");

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        b.pop(&mut out);
        b.pop(&mut out);
        assert!(b.is_finished(), "should be finished once drained");
    }

    #[test]
    fn survives_a_runaway_sender_without_growing_without_bound() {
        let mut b = SpeakerBuffer::new().unwrap();
        let f = frames(1);
        for i in 0..5_000u64 {
            b.push(i * 2, f[0].clone(), false);
        }
        assert!(
            b.buffered_ms() <= MAX_BUFFERED_MS,
            "buffer grew to {} ms",
            b.buffered_ms()
        );
    }

    #[test]
    fn the_ceiling_keeps_the_newest_audio_and_not_the_oldest() {
        // Which end is given up is the whole of it. Clearing the buffer — what
        // this used to do — throws away a talker's sentence for arriving in one
        // lump, and dropping the newest would leave the listener ten seconds
        // behind for the rest of the call.
        let mut b = SpeakerBuffer::new().unwrap();
        let f = frames(1);
        let count = 2_000u64;
        for i in 0..count {
            b.push(i * 2, f[0].clone(), false);
        }
        assert!(b.buffered() > 0, "everything was thrown away");

        let mut out = Vec::new();
        b.pop(&mut out).expect("should have audio to play");
        let played = b.play_slot().expect("a frame was played");
        let newest = (count - 1) * 2;
        assert!(
            newest - played <= MAX_BUFFERED_MS * 2 / 10,
            "playing slot {played} when the newest sent was {newest}"
        );
    }

    #[test]
    fn a_backlog_is_played_off_faster_than_it_arrived() {
        // The point of the whole mechanism. A stall that ends with everything
        // arriving at once must not leave the rider permanently that far
        // behind the conversation.
        let mut b = SpeakerBuffer::new().unwrap();
        // Four seconds, well past the target and past the margin.
        let packets = frames(200);
        for (i, p) in packets.iter().enumerate() {
            b.push(seq(i), p.clone(), false);
        }

        let mut out = Vec::new();
        let mut produced = 0usize;
        let mut consumed = 0usize;
        for _ in 0..100 {
            match b.pop(&mut out) {
                Some(n) => {
                    produced += n;
                    consumed += FRAME_SAMPLES;
                }
                None => break,
            }
        }

        assert!(
            b.playout_speed() > 1.5,
            "four seconds in hand and the speed only reached {}",
            b.playout_speed()
        );
        let rate = consumed as f32 / produced as f32;
        assert!(
            rate > 1.3,
            "played {consumed} samples of audio as {produced}: only {rate:.2}x"
        );
    }

    #[test]
    fn an_ordinary_backlog_is_played_at_normal_speed() {
        // The margin earns its place here. Every burst puts a few frames extra
        // in hand and takes them out again; speeding up for that would mean
        // the cutter running almost all the time, on every call, for a delay
        // no listener could have named.
        let mut b = SpeakerBuffer::new().unwrap();
        let packets = frames(DEFAULT_TARGET_FRAMES + 4);
        for (i, p) in packets.iter().enumerate() {
            b.push(seq(i), p.clone(), false);
        }

        let mut out = Vec::new();
        for _ in 0..packets.len() {
            let Some(n) = b.pop(&mut out) else { break };
            assert_eq!(n, FRAME_SAMPLES, "an ordinary backlog was compressed");
        }
        assert_eq!(b.playout_speed(), 1.0);
    }

    #[test]
    fn the_speed_returns_to_normal_once_the_backlog_is_gone() {
        // Catching up has to end by itself. A speed that stayed up would keep
        // the buffer empty and then race through every word that followed.
        let mut b = SpeakerBuffer::new().unwrap();
        let packets = frames(200);
        for (i, p) in packets.iter().enumerate() {
            b.push(seq(i), p.clone(), false);
        }

        let mut out = Vec::new();
        while b.pop(&mut out).is_some() {}
        assert!(
            b.playout_speed() > 1.0,
            "the catch-up should still be winding down the moment it runs out"
        );

        // Two seconds of the mixer asking and being told there is nothing,
        // which is what a pause between sentences looks like from here.
        for _ in 0..100 {
            b.note_waiting();
        }
        assert_eq!(
            b.playout_speed(),
            1.0,
            "still catching up after a pause with an empty buffer"
        );
    }

    #[test]
    fn the_speed_climbs_and_falls_rather_than_switching() {
        // A step change in rate is heard as a lurch. What makes it gradual is
        // the glide, and what makes the glide necessary is that the speed and
        // the backlog each move the other — left to track exactly, they chase.
        let mut b = SpeakerBuffer::new().unwrap();
        let packets = frames(200);
        for (i, p) in packets.iter().enumerate() {
            b.push(seq(i), p.clone(), false);
        }

        let mut out = Vec::new();
        let mut previous = 1.0f32;
        let mut biggest_step = 0.0f32;
        while b.pop(&mut out).is_some() {
            let now = b.playout_speed();
            biggest_step = biggest_step.max((now - previous).abs());
            previous = now;
        }
        assert!(
            biggest_step < 0.15,
            "the speed jumped by {biggest_step} in one frame"
        );
    }

    #[test]
    fn catching_up_does_not_raise_the_pitch() {
        // The reason this is a period cutter and not a resampler. Reading the
        // samples out faster would shorten the backlog just as well and make
        // everyone sound like a chipmunk doing it.
        let mut enc = VoiceEncoder::new(Quality::Balanced).unwrap();
        let hz = 200.0f32;
        let packets: Vec<Vec<u8>> = (0..200)
            .map(|i| {
                let pcm: Vec<f32> = (0..FRAME_SAMPLES)
                    .map(|s| {
                        let t = (i * FRAME_SAMPLES + s) as f32 / 48_000.0;
                        (2.0 * std::f32::consts::PI * hz * t).sin() * 0.4
                    })
                    .collect();
                enc.encode(&pcm).unwrap()
            })
            .collect();

        let mut b = SpeakerBuffer::new().unwrap();
        b.set_normalisation(false);
        for (i, p) in packets.iter().enumerate() {
            b.push(seq(i), p.clone(), false);
        }

        let mut out = Vec::new();
        let mut played = Vec::new();
        // Skip the first few frames: the speed is still gliding up, and the
        // decoder is still settling.
        let mut frames_seen = 0;
        while let Some(n) = b.pop(&mut out) {
            frames_seen += 1;
            if frames_seen > 20 {
                played.extend_from_slice(&out[..n]);
            }
        }
        assert!(b.playout_speed() > 1.0 || !played.is_empty());

        let crossings = played
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        let measured = crossings as f32 * 48_000.0 / played.len() as f32;
        assert!(
            (measured - hz).abs() < 20.0,
            "a {hz} Hz tone came back at {measured} Hz after catching up"
        );
    }

    #[test]
    fn reset_clears_everything() {
        let mut b = SpeakerBuffer::new().unwrap();
        for (i, f) in frames(3).into_iter().enumerate() {
            b.push(seq(i), f, true);
        }
        b.reset();
        assert_eq!(b.buffered(), 0);
        assert!(!b.is_finished());
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert_eq!(b.pop(&mut out), None);
    }

    #[test]
    fn reordered_packet_after_terminator_does_not_wipe_or_false_start() {
        let packets = frames(6);

        // Late straggler arriving before the terminator packet itself drains
        // must be dropped as late rather than wiping the held terminator.
        let mut before_drain = SpeakerBuffer::new().unwrap();
        before_drain.push(seq(0), packets[0].clone(), false);
        before_drain.push(seq(1), packets[1].clone(), false);
        before_drain.push(seq(3), packets[3].clone(), true);

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert!(before_drain.pop(&mut out).is_some()); // seq(0)
        assert!(before_drain.pop(&mut out).is_some()); // seq(1)
        assert!(before_drain.pop(&mut out).is_some()); // seq(2) concealed
        assert_eq!(before_drain.buffered(), 1);

        before_drain.push(seq(2), packets[2].clone(), false);
        assert_eq!(
            before_drain.buffered(),
            1,
            "a late packet inside an active terminator wiped the queue"
        );
        assert_eq!(before_drain.late_packets(), 1);
        assert!(before_drain.pop(&mut out).is_some()); // seq(3)
        assert!(before_drain.is_finished());

        // Late straggler arriving after the terminator drained must not
        // re-enter `pending` and trigger a false start.
        let mut after_drain = SpeakerBuffer::new().unwrap();
        after_drain.push(seq(0), packets[0].clone(), false);
        after_drain.push(seq(1), packets[1].clone(), false);
        after_drain.push(seq(3), packets[3].clone(), true);
        assert_eq!(drain(&mut after_drain, 6), 4);
        assert!(after_drain.is_finished());

        after_drain.push(seq(2), packets[2].clone(), false);
        assert_eq!(after_drain.buffered(), 0);
        assert!(!after_drain.ready());
        assert!(after_drain.is_finished());
        assert_eq!(after_drain.late_packets(), 1);
    }

    #[test]
    fn back_to_back_monotonic_utterances_respect_target_and_tolerate_reordering() {
        let total = DEFAULT_TARGET_FRAMES + 8;
        let packets = frames(total);
        let mut b = SpeakerBuffer::new().unwrap();

        // First burst ends at seq(3), with seq(2) delayed.
        b.push(seq(0), packets[0].clone(), false);
        b.push(seq(1), packets[1].clone(), false);
        b.push(seq(3), packets[3].clone(), true);
        assert_eq!(drain(&mut b, 6), 4);
        assert!(b.is_finished());

        // Second burst starts with higher monotonic sequence numbers before
        // reaping. It must wait for the target backlog, not inherit `finished`.
        let start = 4usize;
        b.push(seq(start), packets[start].clone(), false);
        assert!(!b.is_finished());
        assert!(
            !b.ready(),
            "stale finished state bypassed the target backlog on the next burst"
        );

        // A delayed packet from the first burst must not pollute the refill.
        b.push(seq(2), packets[2].clone(), false);
        assert_eq!(b.buffered(), 1);
        assert_eq!(b.late_packets(), 1);

        let rest = &packets[start + 1..start + DEFAULT_TARGET_FRAMES];
        for (idx, pkt) in rest.iter().enumerate() {
            b.push(seq(start + 1 + idx), pkt.clone(), false);
        }
        assert!(b.ready());

        // Deliver two later packets while skipping one in the middle so the
        // buffer conceals past it, then deliver the skipped packet late.
        let skipped = start + DEFAULT_TARGET_FRAMES;
        b.push(seq(skipped + 1), packets[skipped + 1].clone(), false);
        b.push(seq(skipped + 2), packets[skipped + 2].clone(), false);

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for _ in 0..=DEFAULT_TARGET_FRAMES {
            assert!(b.pop(&mut out).is_some());
        }
        assert_eq!(b.buffered(), 2);

        b.push(seq(skipped), packets[skipped].clone(), false);
        assert_eq!(
            b.buffered(),
            2,
            "an out-of-order packet in the second burst wiped the buffer"
        );
        assert_eq!(b.late_packets(), 2);
    }

    #[test]
    fn monotonic_utterance_overlapping_previous_terminator_clears_finished() {
        let packets = frames(4);
        let mut b = SpeakerBuffer::new().unwrap();
        b.push(seq(0), packets[0].clone(), false);
        b.push(seq(1), packets[1].clone(), true);
        b.push(seq(2), packets[2].clone(), false);
        assert!(!b.is_finished());

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert!(b.pop(&mut out).is_some());
        assert!(b.pop(&mut out).is_some());
        assert_eq!(b.buffered(), 1);
        assert!(!b.is_finished());
    }

    #[test]
    fn pop_samples_fills_full_frame_while_catching_up() {
        let packets = frames(200);
        let mut b = SpeakerBuffer::new().unwrap();
        b.set_normalisation(false);
        for (i, p) in packets.iter().enumerate() {
            b.push(seq(i), p.clone(), false);
        }

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        for round in 0..40 {
            let n = b.pop_samples(&mut out);
            assert_eq!(n, FRAME_SAMPLES, "round {round} returned a short frame");
            if round >= 20 {
                let tail_rms = crate::audio::dsp::rms(&out[FRAME_SAMPLES * 3 / 4..]);
                assert!(
                    tail_rms > 0.01,
                    "round {round} left a silent tail (rms={tail_rms})"
                );
            }
        }
        assert!(b.playout_speed() > 1.3);
        let consumed = 200 - b.buffered();
        assert!(
            consumed > 50,
            "expected catch-up to consume >50 packets in 40 rounds, consumed {consumed}"
        );
    }

    #[test]
    fn pop_samples_drains_remaining_pcm_before_marking_finished() {
        use opus::{Application, Channels, Encoder};

        let mut enc = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip).unwrap();
        let samples = 6 * 480;
        let pcm: Vec<f32> = (0..samples)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                (2.0 * std::f32::consts::PI * 180.0 * t).sin() * 0.3
            })
            .collect();
        let packet = enc.encode_vec_float(&pcm, 4000).unwrap();

        let mut b = SpeakerBuffer::new().unwrap();
        b.push(0, packet, true);

        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert_eq!(b.pop_samples(&mut out), FRAME_SAMPLES);
        assert!(b.ready());
        assert!(!b.is_finished());

        assert_eq!(b.pop_samples(&mut out), FRAME_SAMPLES);
        assert!(b.ready());
        assert!(!b.is_finished());

        assert_eq!(b.pop_samples(&mut out), FRAME_SAMPLES);
        assert!(!b.ready());
        assert!(b.is_finished());
    }
}
